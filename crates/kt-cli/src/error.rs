//! Structured CLI error taxonomy, semantic exit codes, and actionable fix hints.

use serde::Serialize;
use std::fmt;

/// Semantic exit codes (matching `better-cli` / `sysexits.h` agent conventions).
pub mod exit_code {
    pub const OK: i32 = 0;
    pub const RUNTIME: i32 = 1;
    pub const USAGE: i32 = 2;
    pub const NOT_FOUND: i32 = 3;
    pub const AUTH_OR_LIMIT: i32 = 4;
    pub const CONFLICT: i32 = 5;
    pub const TRANSIENT: i32 = 75;
    pub const CONFIG: i32 = 78;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ErrorCode {
    UsageError,
    ConfirmationRequired,
    NotFound,
    DeviceNotConnected,
    AuthRequired,
    RateLimited,
    Conflict,
    DrmProtected,
    TransientNetwork,
    DeviceBusy,
    ConfigError,
    Cancelled,
    RuntimeError,
}

impl ErrorCode {
    pub const fn exit_code(self) -> i32 {
        match self {
            Self::UsageError | Self::ConfirmationRequired => exit_code::USAGE,
            Self::NotFound | Self::DeviceNotConnected => exit_code::NOT_FOUND,
            Self::AuthRequired | Self::RateLimited => exit_code::AUTH_OR_LIMIT,
            Self::Conflict | Self::DrmProtected => exit_code::CONFLICT,
            Self::TransientNetwork | Self::DeviceBusy => exit_code::TRANSIENT,
            Self::ConfigError => exit_code::CONFIG,
            Self::Cancelled | Self::RuntimeError => exit_code::RUNTIME,
        }
    }

    pub const fn is_transient(self) -> bool {
        matches!(self, Self::TransientNetwork | Self::DeviceBusy)
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct StructuredError {
    pub code: ErrorCode,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fix: Option<String>,
    pub transient: bool,
    pub exit_code: i32,
}

#[derive(Debug)]
pub struct CliError {
    pub inner: StructuredError,
}

impl CliError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            inner: StructuredError {
                code,
                message: message.into(),
                context: None,
                fix: None,
                transient: code.is_transient(),
                exit_code: code.exit_code(),
            },
        }
    }

    pub fn with_context(mut self, ctx: impl Into<String>) -> Self {
        self.inner.context = Some(ctx.into());
        self
    }

    pub fn with_fix(mut self, fix: impl Into<String>) -> Self {
        self.inner.fix = Some(fix.into());
        self
    }

    pub fn usage(msg: impl Into<String>, fix: impl Into<String>) -> Self {
        Self::new(ErrorCode::UsageError, msg).with_fix(fix)
    }

    pub fn confirm_required(action: &str, example_cmd: &str) -> Self {
        Self::new(
            ErrorCode::ConfirmationRequired,
            format!(
                "Refusing destructive action ({action}) without --yes in non-interactive mode."
            ),
        )
        .with_fix(format!(
            "Preview first with `{example_cmd} --dry-run`, or confirm with `{example_cmd} --yes`."
        ))
    }

    pub fn not_found(msg: impl Into<String>, fix: impl Into<String>) -> Self {
        Self::new(ErrorCode::NotFound, msg).with_fix(fix)
    }

    pub fn config(msg: impl Into<String>, fix: impl Into<String>) -> Self {
        Self::new(ErrorCode::ConfigError, msg).with_fix(fix)
    }

    pub fn from_anyhow(err: anyhow::Error, context: impl Into<String>) -> Self {
        let msg = format!("{err:#}");
        let lower = msg.to_ascii_lowercase();
        let ctx = context.into();
        let (code, fix) = if lower.contains("daily") && lower.contains("limit") {
            (
                ErrorCode::RateLimited,
                Some("Sign in with a Z-Library account (`kt online auth login --email ... --password-env ZLIB_PASSWORD`) or wait for your daily quota to reset.".to_owned()),
            )
        } else if lower.contains("auth")
            && (lower.contains("required") || lower.contains("expired"))
        {
            (
                ErrorCode::AuthRequired,
                Some("Authenticate via `kt online auth login --email <EMAIL> --password-env ZLIB_PASSWORD`.".to_owned()),
            )
        } else if lower.contains("drm") {
            (
                ErrorCode::DrmProtected,
                Some("Only DRM-free files can be converted or patched in-place.".to_owned()),
            )
        } else if lower.contains("already exists") || lower.contains("conflict") {
            (
                ErrorCode::Conflict,
                Some("Choose a different output path or remove the conflicting file.".to_owned()),
            )
        } else if lower.contains("no kindle")
            || lower.contains("not connected")
            || lower.contains("connect your kindle")
        {
            (
                ErrorCode::DeviceNotConnected,
                Some(
                    "Plug in and unlock your Kindle via USB, then run `kt device status`."
                        .to_owned(),
                ),
            )
        } else if lower.contains("busy")
            || lower.contains("claimed")
            || lower.contains("calibre")
            || lower.contains("resource busy")
        {
            (
                ErrorCode::DeviceBusy,
                Some(kt_core::fs_util::usb_busy_hint().to_owned()),
            )
        } else if lower.contains("couldn't find")
            || lower.contains("not found")
            || lower.contains("no such file")
        {
            (
                ErrorCode::NotFound,
                Some("Verify the path or target name (`kt device books` or `kt book inspect <PATH>`).".to_owned()),
            )
        } else if lower.contains("timeout")
            || lower.contains("timed out")
            || lower.contains("connection refused")
            || lower.contains("dns")
            || lower.contains("browser verification")
        {
            (
                ErrorCode::TransientNetwork,
                Some("Retry with backoff, or probe mirrors via `kt online auth probe`.".to_owned()),
            )
        } else if lower.contains("cancelled") {
            (ErrorCode::Cancelled, None)
        } else {
            (ErrorCode::RuntimeError, None)
        };
        let mut out = Self::new(code, msg).with_context(ctx);
        if let Some(f) = fix {
            out = out.with_fix(f);
        }
        out
    }

    pub fn exit_code(&self) -> i32 {
        self.inner.exit_code
    }
}

impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.inner.message)
    }
}

impl std::error::Error for CliError {}

impl From<anyhow::Error> for CliError {
    fn from(err: anyhow::Error) -> Self {
        Self::from_anyhow(err, "operation")
    }
}

pub type CliResult<T> = std::result::Result<T, CliError>;

/// Machine-readable exit code table embedded in `kt schema`.
pub fn exit_code_catalog() -> serde_json::Value {
    serde_json::json!([
        { "code": exit_code::OK, "name": "OK", "meaning": "Command completed successfully." },
        { "code": exit_code::RUNTIME, "name": "RUNTIME_ERROR", "meaning": "General runtime failure." },
        { "code": exit_code::USAGE, "name": "USAGE_ERROR", "meaning": "Invalid arguments, validation failure, or missing --yes on destructive action." },
        { "code": exit_code::NOT_FOUND, "name": "NOT_FOUND", "meaning": "File, book, series, or Kindle device not found." },
        { "code": exit_code::AUTH_OR_LIMIT, "name": "AUTH_OR_LIMIT", "meaning": "Authentication required, credentials invalid, or daily download limit reached." },
        { "code": exit_code::CONFLICT, "name": "CONFLICT", "meaning": "Resource conflict or DRM-protected file." },
        { "code": exit_code::TRANSIENT, "name": "TRANSIENT", "meaning": "Temporary network/USB-busy failure; safe to retry with backoff." },
        { "code": exit_code::CONFIG, "name": "CONFIG_ERROR", "meaning": "Invalid or missing configuration key/value." }
    ])
}
