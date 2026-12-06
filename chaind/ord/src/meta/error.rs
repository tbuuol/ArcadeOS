//! Ersatz fuer `anyhow` (in ord-metaprotocols ueberall benutzt, hier nicht offline verfuegbar): dieselben Namen
//! (`Result`, `Context`, `bail!`, `ensure!`, `anyhow!`), damit der portierte Code Zeile fuer Zeile gleich bleibt.
//! Fehler sind Text; die Bedeutung der Regeln haengt nicht davon ab.

use std::fmt::{self, Display};

#[derive(Debug)]
pub struct Error(pub String);

pub type Result<T, E = Error> = std::result::Result<T, E>;

impl Display for Error {
  fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
    f.write_str(&self.0)
  }
}

impl<E: std::error::Error> From<E> for Error {
  fn from(e: E) -> Self {
    Error(e.to_string())
  }
}

impl Error {
  pub fn msg(m: impl Display) -> Self {
    Error(m.to_string())
  }
}

/// Fehler aus chaind's Speicher (Text)
pub fn store(e: String) -> Error {
  Error(e)
}

pub trait Context<T> {
  fn context<C: Display>(self, context: C) -> Result<T>;
  fn with_context<C: Display, F: FnOnce() -> C>(self, f: F) -> Result<T>;
}

impl<T> Context<T> for Option<T> {
  fn context<C: Display>(self, context: C) -> Result<T> {
    self.ok_or_else(|| Error(context.to_string()))
  }
  fn with_context<C: Display, F: FnOnce() -> C>(self, f: F) -> Result<T> {
    self.ok_or_else(|| Error(f().to_string()))
  }
}

impl<T, E: Display> Context<T> for std::result::Result<T, E> {
  fn context<C: Display>(self, context: C) -> Result<T> {
    self.map_err(|e| Error(format!("{context}: {e}")))
  }
  fn with_context<C: Display, F: FnOnce() -> C>(self, f: F) -> Result<T> {
    self.map_err(|e| Error(format!("{}: {e}", f())))
  }
}

macro_rules! anyhow {
  ($($t:tt)*) => { $crate::meta::error::Error(format!($($t)*)) };
}

macro_rules! bail {
  ($($t:tt)*) => { return Err($crate::meta::error::Error(format!($($t)*)).into()) };
}

macro_rules! ensure {
  ($cond:expr, $($t:tt)*) => {
    if !$cond {
      return Err($crate::meta::error::Error(format!($($t)*)).into());
    }
  };
}

/// log::debug! der Referenz: chaind fuehrt das log-Crate nicht; die Argumente werden geprueft, nichts ausgegeben
macro_rules! debug {
    ($($t:tt)*) => {{
        let _ = format_args!($($t)*);
    }};
}

pub(crate) use {anyhow, bail, debug, ensure};
