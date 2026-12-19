use std::fmt;

/// Errors returned by the LocalAPI client.
#[derive(Debug)]
pub enum Error {
    /// tailscaled is not running, or its socket does not exist.
    NotRunning(std::io::Error),
    /// tailscaled refused the request because this user is neither root nor
    /// the configured operator (`tailscale set --operator=$USER`).
    AccessDenied(String),
    /// Any other non-success HTTP status.
    Http { status: u16, message: String },
    Io(std::io::Error),
    Hyper(hyper::Error),
    Json(serde_json::Error),
    Timeout,
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

impl Error {
    pub fn is_access_denied(&self) -> bool {
        matches!(self, Error::AccessDenied(_))
    }

    pub fn is_not_running(&self) -> bool {
        matches!(self, Error::NotRunning(_))
    }

    /// Builds an error from a non-success response. tailscaled answers with
    /// either a plain-text body or `{"error": "..."}`.
    pub(crate) fn from_response(status: u16, body: &[u8]) -> Self {
        #[derive(serde::Deserialize)]
        struct JsonErr {
            #[serde(alias = "Error")]
            error: String,
        }
        let message = match serde_json::from_slice::<JsonErr>(body) {
            Ok(e) => e.error,
            Err(_) => String::from_utf8_lossy(body).trim().to_string(),
        };
        if status == 403 {
            Error::AccessDenied(message)
        } else {
            Error::Http { status, message }
        }
    }

    /// A short, user-presentable description.
    pub fn user_message(&self) -> String {
        match self {
            Error::NotRunning(_) => "The Tailscale service (tailscaled) is not running.".into(),
            Error::AccessDenied(_) => {
                "Permission denied: this user is not allowed to change Tailscale settings. \
                 Grant access from the setup page (sets you as Tailscale operator)."
                    .into()
            }
            Error::Http { message, .. } if !message.is_empty() => message.clone(),
            Error::Http { status, .. } => format!("tailscaled returned HTTP {status}"),
            Error::Timeout => "tailscaled did not respond in time.".into(),
            other => other.to_string(),
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::NotRunning(e) => write!(f, "tailscaled is not running ({e})"),
            Error::AccessDenied(m) => write!(f, "access denied: {m}"),
            Error::Http { status, message } => write!(f, "HTTP {status}: {message}"),
            Error::Io(e) => write!(f, "I/O error: {e}"),
            Error::Hyper(e) => write!(f, "HTTP error: {e}"),
            Error::Json(e) => write!(f, "invalid JSON from tailscaled: {e}"),
            Error::Timeout => write!(f, "request to tailscaled timed out"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::NotRunning(e) | Error::Io(e) => Some(e),
            Error::Hyper(e) => Some(e),
            Error::Json(e) => Some(e),
            _ => None,
        }
    }
}

impl From<serde_json::Error> for Error {
    fn from(e: serde_json::Error) -> Self {
        Error::Json(e)
    }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}
