/// Maximum number of harness instances accepted in one control-plane response
/// or pooling calculation.
pub const MAX_AI_HARNESS_INSTANCES: usize = 64;
/// Maximum number of model catalog entries accepted for one harness instance.
pub const MAX_AI_HARNESS_MODELS: usize = 256;
/// Maximum number of provider option descriptors on one model entry.
pub const MAX_AI_HARNESS_MODEL_OPTIONS: usize = 32;
/// Maximum number of choices on one select option descriptor.
pub const MAX_AI_HARNESS_OPTION_CHOICES: usize = 64;
/// Maximum aggregate option descriptors across all models returned for one
/// harness catalog query.
pub const MAX_AI_HARNESS_CATALOG_TOTAL_OPTIONS: usize = 1_024;
/// Maximum aggregate select choices across all models returned for one
/// harness catalog query.
pub const MAX_AI_HARNESS_CATALOG_TOTAL_CHOICES: usize = 4_096;
/// Maximum number of quota windows on one harness quota snapshot.
pub const MAX_AI_HARNESS_QUOTA_WINDOWS: usize = 64;
/// Maximum number of model IDs scoping one quota window.
pub const MAX_AI_HARNESS_QUOTA_MODEL_IDS: usize = 64;
/// Maximum number of credential fields in one interactive credential prompt.
pub const MAX_AI_HARNESS_CREDENTIAL_FIELDS: usize = 16;
/// Maximum UTF-8 bytes accepted in a redacted terminal-auth output excerpt.
pub const MAX_AI_HARNESS_TERMINAL_OUTPUT_BYTES: usize = 16 * 1024;
/// Maximum UTF-8 bytes accepted for a driver kind identifier.
pub const MAX_AI_HARNESS_DRIVER_KIND_BYTES: usize = 64;
/// Maximum UTF-8 bytes accepted for a harness instance or option identifier.
pub const MAX_AI_HARNESS_IDENTIFIER_BYTES: usize = 128;
/// Maximum UTF-8 bytes accepted for a display label, version, or status line.
pub const MAX_AI_HARNESS_DISPLAY_BYTES: usize = 256;
/// Maximum UTF-8 bytes accepted for a display-only manual command string or
/// one fixed updater argument.
pub const MAX_AI_HARNESS_COMMAND_BYTES: usize = 512;
/// Maximum number of arguments in a reviewed update argv plan.
pub const MAX_AI_HARNESS_UPDATE_ARGV: usize = 32;
/// Maximum UTF-8 bytes accepted for an auth interaction URL.
pub const MAX_AI_HARNESS_URL_BYTES: usize = 2_048;
/// Maximum UTF-8 bytes accepted for a write-only callback or credential value.
pub const MAX_AI_HARNESS_SECRET_INPUT_BYTES: usize = 16 * 1024;
