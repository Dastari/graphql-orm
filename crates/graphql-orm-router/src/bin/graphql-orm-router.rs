//! Standalone CLI binary for validating and running `graphql-orm-router` from a JSON configuration file.

use std::{fmt::Display, io::Write, path::PathBuf, process::ExitCode};

use graphql_orm_router::RouterFileConfig;

const CONFIG_ENV: &str = "GRAPHQL_ORM_ROUTER_CONFIG";

fn main() -> ExitCode {
    install_panic_hook();
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            write_line(
                std::io::stderr(),
                format_args!("graphql-orm-router: {error}"),
            );
            ExitCode::FAILURE
        }
    }
}

/// Writes a line that nobody may be able to read any more, for example because
/// the program that collected it has ended. `println!` and `eprintln!` panic in
/// that case, and a panic inside the panic hook would end the process.
fn write_line(mut output: impl Write, line: impl Display) {
    let _ = writeln!(output, "{line}");
}

fn install_panic_hook() {
    std::panic::set_hook(Box::new(|panic| {
        write_line(std::io::stderr(), describe_panic(panic));
    }));
}

/// Says where a panic happened without its message, which can quote a document,
/// a variable or a credential.
fn describe_panic(panic: &std::panic::PanicHookInfo<'_>) -> String {
    match panic.location() {
        Some(location) => format!("graphql-orm-router: panic at {location}"),
        None => "graphql-orm-router: panic".to_owned(),
    }
}

fn run() -> Result<(), String> {
    let arguments = parse_arguments()?;
    if arguments.help {
        write_line(
            std::io::stdout(),
            "Usage: graphql-orm-router --config <router.json> [--check | --listen-stdin]\n\
             \n\
             GRAPHQL_ORM_ROUTER_CONFIG may supply the path. Listener overrides use\n\
             GRAPHQL_ORM_ROUTER_LISTENER and GRAPHQL_ORM_ROUTER_ADMIN_LISTENER.\n\
             On Unix, --listen-stdin accepts a bound TCP listener on stdin.",
        );
        return Ok(());
    }
    let path = arguments
        .config
        .or_else(|| std::env::var_os(CONFIG_ENV).map(PathBuf::from))
        .ok_or_else(|| format!("a --config path or {CONFIG_ENV} is required"))?;
    let config = RouterFileConfig::load_json(path)
        .and_then(RouterFileConfig::into_router_config)
        .map_err(|error| error.to_string())?;

    if arguments.check && arguments.listen_stdin {
        return Err("--check cannot be combined with --listen-stdin".to_owned());
    }
    if arguments.check {
        // Only a serving router sets up its configured logging.
        let _ = tracing::subscriber::set_global_default(AuthenticationWarnings);
        hive_router::ntex::rt::System::build()
            .name("graphql-orm-router-check")
            .build(hive_router::ntex::rt::DefaultRuntime)
            .block_on(async move {
                let websocket_max_result_bytes = config
                    .subscriptions()
                    .map(graphql_orm_router::SubscriptionConfig::max_result_bytes);
                let prepared = config.prepare().await.map_err(|error| error.to_string())?;
                match websocket_max_result_bytes {
                    Some(max_result_bytes) => write_line(
                        std::io::stdout(),
                        format_args!(
                            "configuration ready: graph_version={} graph_fingerprint={} websocket_max_result_bytes={}",
                            prepared.active_graph().version(),
                            prepared.active_graph().fingerprint(),
                            max_result_bytes,
                        ),
                    ),
                    None => write_line(
                        std::io::stdout(),
                        format_args!(
                            "configuration ready: graph_version={} graph_fingerprint={}",
                            prepared.active_graph().version(),
                            prepared.active_graph().fingerprint(),
                        ),
                    ),
                }
                Ok(())
            })
    } else if arguments.listen_stdin {
        #[cfg(unix)]
        {
            use std::os::fd::AsFd;
            let descriptor = std::io::stdin()
                .as_fd()
                .try_clone_to_owned()
                .map_err(|error| format!("failed to duplicate listener from stdin: {error}"))?;
            let listener = std::net::TcpListener::from(descriptor);
            graphql_orm_router::run_with_listener(config, listener)
                .map_err(|error| error.to_string())
        }
        #[cfg(not(unix))]
        {
            Err("--listen-stdin is supported only on Unix".to_owned())
        }
    } else {
        graphql_orm_router::run(config).map_err(|error| error.to_string())
    }
}

/// Prints authentication warnings to standard error during `--check`, which
/// succeeds although an optional role-scope catalogue could not be loaded.
struct AuthenticationWarnings;

impl tracing::Subscriber for AuthenticationWarnings {
    fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
        metadata.is_event()
            && *metadata.level() <= tracing::Level::WARN
            && metadata.target() == "graphql_orm_router::jwt"
    }

    fn event(&self, event: &tracing::Event<'_>) {
        let mut line = WarningLine::default();
        event.record(&mut line);
        write_line(
            std::io::stderr(),
            format_args!(
                "graphql-orm-router: warning: {}{}",
                line.message, line.fields
            ),
        );
    }

    // No span is enabled, so the rest is never used.
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

#[derive(Default)]
struct WarningLine {
    message: String,
    fields: String,
}

impl tracing::field::Visit for WarningLine {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            self.message = format!("{value:?}");
        } else {
            self.fields.push_str(&format!("; {field}: {value:?}"));
        }
    }
}

#[derive(Default)]
struct Arguments {
    config: Option<PathBuf>,
    check: bool,
    listen_stdin: bool,
    help: bool,
}

fn parse_arguments() -> Result<Arguments, String> {
    let mut result = Arguments::default();
    let mut values = std::env::args_os().skip(1);
    while let Some(value) = values.next() {
        match value.to_str() {
            Some("--config") => {
                if result.config.is_some() {
                    return Err("--config may be supplied only once".to_owned());
                }
                result.config = Some(
                    values
                        .next()
                        .map(PathBuf::from)
                        .ok_or_else(|| "--config requires a path".to_owned())?,
                );
            }
            Some("--check") => result.check = true,
            Some("--listen-stdin") => result.listen_stdin = true,
            Some("--help" | "-h") => result.help = true,
            _ => return Err("unknown or non-UTF-8 command-line argument".to_owned()),
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use std::{
        process::{Command, Stdio},
        sync::mpsc,
    };

    const UNREADABLE_STDERR: &str = "GRAPHQL_ORM_ROUTER_TEST_UNREADABLE_STDERR";

    /// Runs itself again in a process whose standard error nobody reads.
    #[test]
    fn a_panic_is_survived_when_standard_error_is_closed() {
        if std::env::var_os(UNREADABLE_STDERR).is_some() {
            super::install_panic_hook();
            assert!(std::panic::catch_unwind(|| panic!("contained")).is_err());
            return;
        }
        let (reader, writer) = std::io::pipe().unwrap();
        drop(reader);
        let status = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "tests::a_panic_is_survived_when_standard_error_is_closed",
                "--nocapture",
            ])
            .env(UNREADABLE_STDERR, "1")
            .stdout(Stdio::null())
            .stderr(writer)
            .status()
            .unwrap();
        assert!(status.success(), "{status}");
    }

    #[test]
    fn a_panic_is_reported_without_its_message() {
        let (sender, reports) = mpsc::channel();
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |panic| {
            let _ = sender.send(super::describe_panic(panic));
        }));
        let panicked = std::panic::catch_unwind(|| panic!("secret value"));
        std::panic::set_hook(previous);
        assert!(panicked.is_err());
        let report = reports.recv().unwrap();
        assert!(report.contains(file!()), "{report}");
        assert!(!report.contains("secret"), "{report}");
    }
}
