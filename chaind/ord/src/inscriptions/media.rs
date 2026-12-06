//! `src/inscriptions/media.rs` (ord-litecoin 0.29.1): Content-Type -> Medienart. Die Brotli-Modi und Dateiendungen
//! der Tabelle dienen nur dem Wallet (Komprimieren/Einlesen von Dateien) und entfallen.

use std::fmt::{self, Display, Formatter};
use std::str::FromStr;

#[derive(Debug, PartialEq, Copy, Clone)]
pub enum Media {
  Audio,
  Code(Language),
  Font,
  Iframe,
  Image(ImageRendering),
  Markdown,
  Model,
  Pdf,
  Text,
  Unknown,
  Video,
}

#[derive(Debug, PartialEq, Copy, Clone)]
pub enum Language {
  Css,
  JavaScript,
  Json,
  Python,
  Yaml,
}

impl Display for Language {
  fn fmt(&self, f: &mut Formatter) -> fmt::Result {
    write!(
      f,
      "{}",
      match self {
        Self::Css => "css",
        Self::JavaScript => "javascript",
        Self::Json => "json",
        Self::Python => "python",
        Self::Yaml => "yaml",
      }
    )
  }
}

#[derive(Debug, PartialEq, Copy, Clone)]
pub enum ImageRendering {
  Auto,
  Pixelated,
}

impl Display for ImageRendering {
  fn fmt(&self, f: &mut Formatter) -> fmt::Result {
    write!(
      f,
      "{}",
      match self {
        Self::Auto => "auto",
        Self::Pixelated => "pixelated",
      }
    )
  }
}

use self::{ImageRendering::*, Language::*, Media::*};

impl Media {
  #[rustfmt::skip]
  pub const TABLE: &'static [(&'static str, Media)] = &[
    ("application/cbor",            Unknown),
    ("application/json",            Code(Json)),
    ("application/octet-stream",    Unknown),
    ("application/pdf",             Pdf),
    ("application/pgp-signature",   Text),
    ("application/protobuf",        Unknown),
    ("application/x-bittorrent",    Unknown),
    ("application/x-javascript",    Code(JavaScript)),
    ("application/yaml",            Code(Yaml)),
    ("audio/flac",                  Audio),
    ("audio/mpeg",                  Audio),
    ("audio/ogg",                   Audio),
    ("audio/ogg;codecs=opus",       Audio),
    ("audio/wav",                   Audio),
    ("font/otf",                    Font),
    ("font/ttf",                    Font),
    ("font/woff",                   Font),
    ("font/woff2",                  Font),
    ("image/apng",                  Image(Pixelated)),
    ("image/avif",                  Image(Auto)),
    ("image/gif",                   Image(Pixelated)),
    ("image/jpeg",                  Image(Pixelated)),
    ("image/jxl",                   Image(Auto)),
    ("image/png",                   Image(Pixelated)),
    ("image/svg+xml",               Iframe),
    ("image/webp",                  Image(Pixelated)),
    ("model/gltf+json",             Model),
    ("model/gltf-binary",           Model),
    ("model/stl",                   Unknown),
    ("text/css",                    Code(Css)),
    ("text/html",                   Iframe),
    ("text/html;charset=utf-8",     Iframe),
    ("text/javascript",             Code(JavaScript)),
    ("text/markdown",               Markdown),
    ("text/markdown;charset=utf-8", Markdown),
    ("text/plain",                  Text),
    ("text/plain;charset=utf-8",    Text),
    ("text/x-python",               Code(Python)),
    ("video/mp4",                   Video),
    ("video/webm",                  Video),
  ];
}

impl FromStr for Media {
  type Err = String;

  fn from_str(s: &str) -> Result<Self, Self::Err> {
    for entry in Self::TABLE {
      if entry.0 == s {
        return Ok(entry.1);
      }
    }

    Err(format!("unknown content type: {s}"))
  }
}
