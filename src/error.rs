use std::{fmt, io};

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug)]
pub enum Error {
    Io(io::Error),
    Truncated,
    Invalid(&'static str),
    Detail(String),
    LengthOverflow,
    WindowFull,
    Timeout,
    Cancelled,
    Disconnected,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "{e}"),
            Self::Truncated => f.write_str("truncated binary data"),
            Self::Invalid(s) => write!(f, "invalid {s}"),
            Self::Detail(s) => f.write_str(s),
            Self::LengthOverflow => f.write_str("payload exceeds its wire length limit"),
            Self::WindowFull => f.write_str("reliable send window is full"),
            Self::Timeout => f.write_str("operation timed out"),
            Self::Cancelled => f.write_str("operation cancelled"),
            Self::Disconnected => f.write_str("connection is closed"),
        }
    }
}
impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(e) => Some(e),
            _ => None,
        }
    }
}
impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}
impl From<serde_json::Error> for Error {
    fn from(e: serde_json::Error) -> Self {
        Self::Detail(e.to_string())
    }
}
impl From<image::ImageError> for Error {
    fn from(e: image::ImageError) -> Self {
        Self::Detail(e.to_string())
    }
}
impl From<zip::result::ZipError> for Error {
    fn from(e: zip::result::ZipError) -> Self {
        Self::Detail(e.to_string())
    }
}
