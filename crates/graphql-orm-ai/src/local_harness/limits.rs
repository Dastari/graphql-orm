use std::time::Duration;

use crate::ProviderError;

const MAXIMUM_FRAME_BYTES: usize = 16 * 1024 * 1024;
const MAXIMUM_TOTAL_OUTPUT_BYTES: usize = 64 * 1024 * 1024;
const MAXIMUM_STDERR_BYTES: usize = 64 * 1024;
const MAXIMUM_FRAMES: usize = 65_536;
const MAXIMUM_TIMEOUT: Duration = Duration::from_secs(60 * 60);
const MAXIMUM_MEMORY_BYTES: u64 = 1024 * 1024 * 1024 * 1024;

/// Resource ceilings that a trusted local-harness launcher must enforce.
///
/// These values are deployment limits, not evidence that an operating-system
/// sandbox actually applied them. Implementations of
/// [`AiLocalHarnessProcessLauncher`](super::AiLocalHarnessProcessLauncher)
/// remain responsible for fail-closed enforcement before an executable
/// receives request bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AiLocalHarnessLimits {
    maximum_request_bytes: usize,
    maximum_frame_bytes: usize,
    maximum_total_output_bytes: usize,
    maximum_stderr_bytes: usize,
    maximum_frames: usize,
    startup_timeout: Duration,
    turn_timeout: Duration,
    shutdown_timeout: Duration,
    maximum_memory_bytes: u64,
    maximum_cpu_time: Duration,
}

impl AiLocalHarnessLimits {
    /// Builds an exact set of process and protocol ceilings.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::InvalidConfiguration`] when a value is zero,
    /// internally inconsistent, or exceeds the crate's hard safety ceiling.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        maximum_request_bytes: usize,
        maximum_frame_bytes: usize,
        maximum_total_output_bytes: usize,
        maximum_stderr_bytes: usize,
        maximum_frames: usize,
        startup_timeout: Duration,
        turn_timeout: Duration,
        shutdown_timeout: Duration,
        maximum_memory_bytes: u64,
        maximum_cpu_time: Duration,
    ) -> Result<Self, ProviderError> {
        let limits = Self {
            maximum_request_bytes,
            maximum_frame_bytes,
            maximum_total_output_bytes,
            maximum_stderr_bytes,
            maximum_frames,
            startup_timeout,
            turn_timeout,
            shutdown_timeout,
            maximum_memory_bytes,
            maximum_cpu_time,
        };
        limits.validate()?;
        Ok(limits)
    }

    pub(super) fn validate(self) -> Result<(), ProviderError> {
        if self.maximum_request_bytes == 0
            || self.maximum_request_bytes > self.maximum_frame_bytes
            || self.maximum_frame_bytes == 0
            || self.maximum_frame_bytes > MAXIMUM_FRAME_BYTES
            || self.maximum_total_output_bytes < self.maximum_frame_bytes
            || self.maximum_total_output_bytes > MAXIMUM_TOTAL_OUTPUT_BYTES
            || self.maximum_stderr_bytes == 0
            || self.maximum_stderr_bytes > MAXIMUM_STDERR_BYTES
            || self.maximum_frames == 0
            || self.maximum_frames > MAXIMUM_FRAMES
            || invalid_timeout(self.startup_timeout)
            || invalid_timeout(self.turn_timeout)
            || invalid_timeout(self.shutdown_timeout)
            || self.maximum_memory_bytes == 0
            || self.maximum_memory_bytes > MAXIMUM_MEMORY_BYTES
            || invalid_timeout(self.maximum_cpu_time)
        {
            return Err(ProviderError::InvalidConfiguration(
                "invalid local-harness resource limits".to_owned(),
            ));
        }
        Ok(())
    }

    /// Maximum serialized request-frame bytes.
    pub const fn maximum_request_bytes(self) -> usize {
        self.maximum_request_bytes
    }

    /// Maximum bytes in one stdout JSON line.
    pub const fn maximum_frame_bytes(self) -> usize {
        self.maximum_frame_bytes
    }

    /// Maximum total stdout bytes for one turn.
    pub const fn maximum_total_output_bytes(self) -> usize {
        self.maximum_total_output_bytes
    }

    /// Maximum discarded stderr bytes for one turn.
    pub const fn maximum_stderr_bytes(self) -> usize {
        self.maximum_stderr_bytes
    }

    /// Maximum stdout event frames for one turn.
    pub const fn maximum_frames(self) -> usize {
        self.maximum_frames
    }

    /// Maximum launch plus initial-input handoff time.
    pub const fn startup_timeout(self) -> Duration {
        self.startup_timeout
    }

    /// Maximum wall time after the request handoff.
    pub const fn turn_timeout(self) -> Duration {
        self.turn_timeout
    }

    /// Maximum graceful/forced termination wait.
    pub const fn shutdown_timeout(self) -> Duration {
        self.shutdown_timeout
    }

    /// Maximum process-tree memory requested from the sandbox.
    pub const fn maximum_memory_bytes(self) -> u64 {
        self.maximum_memory_bytes
    }

    /// Maximum process-tree CPU time requested from the sandbox.
    pub const fn maximum_cpu_time(self) -> Duration {
        self.maximum_cpu_time
    }
}

impl Default for AiLocalHarnessLimits {
    fn default() -> Self {
        Self {
            maximum_request_bytes: 2 * 1024 * 1024,
            maximum_frame_bytes: 2 * 1024 * 1024,
            maximum_total_output_bytes: 16 * 1024 * 1024,
            maximum_stderr_bytes: 16 * 1024,
            maximum_frames: 16_384,
            startup_timeout: Duration::from_secs(10),
            turn_timeout: Duration::from_secs(120),
            shutdown_timeout: Duration::from_secs(5),
            maximum_memory_bytes: 4 * 1024 * 1024 * 1024,
            maximum_cpu_time: Duration::from_secs(120),
        }
    }
}

fn invalid_timeout(duration: Duration) -> bool {
    duration.is_zero() || duration > MAXIMUM_TIMEOUT
}
