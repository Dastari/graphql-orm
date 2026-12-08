use std::sync::{Arc, Mutex};

use super::support::map_protection;
use crate::{AiError, ContentProtectionError};

type EventFields = Vec<(String, String)>;
type CapturedEvent = (&'static str, EventFields);

#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<CapturedEvent>>>);

impl tracing::Subscriber for Capture {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }

    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }

    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}

    fn event(&self, event: &tracing::Event<'_>) {
        #[derive(Default)]
        struct Fields(Vec<(String, String)>);
        impl tracing::field::Visit for Fields {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                self.0.push((field.name().to_owned(), format!("{value:?}")));
            }

            fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
                self.0.push((field.name().to_owned(), value.to_owned()));
            }
        }

        assert_eq!(*event.metadata().level(), tracing::Level::DEBUG);
        let mut fields = Fields::default();
        event.record(&mut fields);
        fields.0.sort_unstable();
        self.0
            .lock()
            .unwrap()
            .push((event.metadata().target(), fields.0));
    }
}

#[test]
fn skill_protection_diagnostics_keep_only_fixed_codes() {
    let capture = Capture::default();
    tracing::subscriber::with_default(capture.clone(), || {
        assert!(matches!(
            map_protection(ContentProtectionError::PolicyNotReady),
            AiError::RuntimeNotReady
        ));
        for error in [
            ContentProtectionError::KeyUnavailable,
            ContentProtectionError::ValidationFailed,
            ContentProtectionError::Unsupported,
        ] {
            assert!(matches!(map_protection(error), AiError::PersistenceFailed));
        }
    });

    let expected = ["key_unavailable", "validation_failed", "unsupported"].map(|code| {
        (
            "graphql_orm_ai::orm_skills",
            vec![
                ("code".to_owned(), code.to_owned()),
                (
                    "message".to_owned(),
                    "AI skill content protection failed".to_owned(),
                ),
            ],
        )
    });
    assert_eq!(*capture.0.lock().unwrap(), expected);
}

#[test]
fn remaining_protection_diagnostics_keep_only_fixed_codes() {
    let capture = Capture::default();
    let mappings = [
        (
            "approval",
            crate::orm_approvals::map_protection as fn(_) -> _,
        ),
        ("attachment", crate::orm_attachments::map_protection),
        (
            "context_compaction",
            crate::orm_context_compaction::map_protection,
        ),
    ];
    tracing::subscriber::with_default(capture.clone(), || {
        for (_, map) in mappings {
            assert!(matches!(
                map(ContentProtectionError::PolicyNotReady),
                AiError::RuntimeNotReady
            ));
            for error in [
                ContentProtectionError::KeyUnavailable,
                ContentProtectionError::ValidationFailed,
                ContentProtectionError::Unsupported,
            ] {
                assert!(matches!(map(error), AiError::PersistenceFailed));
            }
        }
    });

    let expected = mappings
        .into_iter()
        .flat_map(|(operation, _)| {
            ["key_unavailable", "validation_failed", "unsupported"].map(|code| {
                (
                    "graphql_orm_ai::content_protection",
                    vec![
                        ("code".to_owned(), code.to_owned()),
                        (
                            "message".to_owned(),
                            "AI content protection failed".to_owned(),
                        ),
                        ("operation".to_owned(), operation.to_owned()),
                    ],
                )
            })
        })
        .collect::<Vec<_>>();
    assert_eq!(*capture.0.lock().unwrap(), expected);
}
