//! `src/inscriptions/inscription.rs` (ord-litecoin 0.29.1): die Felder und ihre Lesart. Das Bauen neuer
//! Inscriptions (Wallet, Brotli-Komprimieren) fehlt hier.

use super::inscription_id::InscriptionId;
use super::tag::Tag;
use super::media::Media;
use crate::properties::Properties;
use crate::script::{Builder, ScriptBuf, Witness, OP_ENDIF, OP_FALSE, OP_IF};
use std::borrow::Cow;
use std::io::Read;

pub const MAX_COMPRESSED_PROPERTIES_SIZE: usize = 4_000_000;
pub const MAX_PROPERTIES_COMPRESSION_RATIO: usize = 30;
/// `BROTLI_BUFFER_SIZE` (src/lib.rs)
pub const BROTLI_BUFFER_SIZE: usize = 4096;

#[derive(Debug, PartialEq, Clone, Eq, Default)]
pub struct Inscription {
  pub body: Option<Vec<u8>>,
  pub content_encoding: Option<Vec<u8>>,
  pub content_type: Option<Vec<u8>>,
  pub delegate: Option<Vec<u8>>,
  pub duplicate_field: bool,
  pub incomplete_field: bool,
  pub metadata: Option<Vec<u8>>,
  pub metaprotocol: Option<Vec<u8>>,
  pub parents: Vec<Vec<u8>>,
  pub pointer: Option<Vec<u8>>,
  pub properties: Option<Vec<u8>>,
  pub property_encoding: Option<Vec<u8>>,
  pub rune: Option<Vec<u8>>,
  pub unrecognized_even_field: bool,
}

impl Inscription {
  pub fn pointer_value(pointer: u64) -> Vec<u8> {
    let mut bytes = pointer.to_le_bytes().to_vec();

    while bytes.last().copied() == Some(0) {
      bytes.pop();
    }

    bytes
  }

  /// `append_reveal_script_to_builder` (Tests; Feldreihenfolge wie ord)
  pub fn append_reveal_script_to_builder(&self, mut builder: Builder) -> Builder {
    builder = builder.push_opcode(OP_FALSE).push_opcode(OP_IF).push_slice(&super::envelope::PROTOCOL_ID);

    let append = |b: Builder, tag: Tag, value: &Option<Vec<u8>>, chunked: bool| -> Builder {
      let mut b = b;
      if let Some(value) = value {
        if chunked {
          for chunk in value.chunks(super::MAX_SCRIPT_ELEMENT_SIZE) {
            b = b.push_slice(&tag.bytes()).push_slice(chunk);
          }
        } else {
          b = b.push_slice(&tag.bytes()).push_slice(value);
        }
      }
      b
    };

    builder = append(builder, Tag::ContentType, &self.content_type, false);
    builder = append(builder, Tag::ContentEncoding, &self.content_encoding, false);
    builder = append(builder, Tag::Metaprotocol, &self.metaprotocol, false);
    for parent in &self.parents {
      builder = builder.push_slice(&Tag::Parent.bytes()).push_slice(parent);
    }
    builder = append(builder, Tag::Delegate, &self.delegate, false);
    builder = append(builder, Tag::Pointer, &self.pointer, false);
    builder = append(builder, Tag::Metadata, &self.metadata, true);
    builder = append(builder, Tag::Rune, &self.rune, false);
    builder = append(builder, Tag::Properties, &self.properties, true);
    builder = append(builder, Tag::PropertyEncoding, &self.property_encoding, false);

    if let Some(body) = &self.body {
      builder = builder.push_slice(&super::envelope::BODY_TAG);
      for chunk in body.chunks(super::MAX_SCRIPT_ELEMENT_SIZE) {
        builder = builder.push_slice(chunk);
      }
    }

    builder.push_opcode(OP_ENDIF)
  }

  pub fn append_reveal_script(&self, builder: Builder) -> ScriptBuf {
    self.append_reveal_script_to_builder(builder).into_script()
  }

  /// `to_witness` (Tests): [Skript, leer]
  pub fn to_witness(&self) -> Witness {
    let mut witness = Witness::new();
    witness.push(self.append_reveal_script(Builder::new()));
    witness.push([]);
    witness
  }

  pub fn body(&self) -> Option<&[u8]> {
    Some(self.body.as_ref()?)
  }

  pub fn content_length(&self) -> Option<usize> {
    Some(self.body()?.len())
  }

  pub fn content_type(&self) -> Option<&str> {
    std::str::from_utf8(self.content_type.as_ref()?).ok()
  }

  pub fn delegate(&self) -> Option<InscriptionId> {
    InscriptionId::from_value(self.delegate.as_deref()?)
  }

  pub fn metaprotocol(&self) -> Option<&str> {
    std::str::from_utf8(self.metaprotocol.as_ref()?).ok()
  }

  pub fn parents(&self) -> Vec<InscriptionId> {
    self.parents.iter().filter_map(|parent| InscriptionId::from_value(parent)).collect()
  }

  pub fn pointer(&self) -> Option<u64> {
    let value = self.pointer.as_ref()?;

    if value.iter().skip(8).copied().any(|byte| byte != 0) {
      return None;
    }

    let pointer = [
      value.first().copied().unwrap_or(0),
      value.get(1).copied().unwrap_or(0),
      value.get(2).copied().unwrap_or(0),
      value.get(3).copied().unwrap_or(0),
      value.get(4).copied().unwrap_or(0),
      value.get(5).copied().unwrap_or(0),
      value.get(6).copied().unwrap_or(0),
      value.get(7).copied().unwrap_or(0),
    ];

    Some(u64::from_le_bytes(pointer))
  }

  pub fn media(&self) -> Media {
    if self.body.is_none() {
      return Media::Unknown;
    }

    let Some(content_type) = self.content_type() else {
      return Media::Unknown;
    };

    content_type.parse().unwrap_or(Media::Unknown)
  }

  /// `metadata()`: CBOR -> ciborium::Value (ord: `ciborium::from_reader(...).ok()`)
  pub fn metadata(&self) -> Option<ciborium::Value> {
    ciborium::from_reader(std::io::Cursor::new(self.metadata.as_ref()?)).ok()
  }

  pub fn hidden(&self) -> bool {
    use regex::bytes::Regex;
    use std::sync::LazyLock;

    const BVM_NETWORK: &[u8] = b"<body style=\"background:#F61;color:#fff;\">\
                        <h1 style=\"height:100%\">bvm.network</h1></body>";

    static BRC_420: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\s*/content/[[:xdigit:]]{64}i\d+\s*$").unwrap());

    self.body().map(|body| BRC_420.is_match(body) || body.starts_with(BVM_NETWORK)).unwrap_or_default()
      || self.metaprotocol.is_some()
      || matches!(self.media(), Media::Code(_) | Media::Text | Media::Unknown)
  }

  pub fn properties(&self) -> Properties {
    self.properties_cbor().map(|cbor| Properties::from_cbor(&cbor)).unwrap_or_default()
  }

  fn properties_cbor(&self) -> Option<Cow<'_, [u8]>> {
    let value = self.properties.as_deref()?;

    if let Some(encoding) = &self.property_encoding {
      if encoding != super::BROTLI.as_bytes() {
        return None;
      }

      let max = value.len().saturating_mul(MAX_PROPERTIES_COMPRESSION_RATIO).min(MAX_COMPRESSED_PROPERTIES_SIZE);

      let mut decompressor = brotli_decompressor::Decompressor::new(value, BROTLI_BUFFER_SIZE);

      let mut value = Vec::new();

      let mut buffer = vec![0; BROTLI_BUFFER_SIZE];

      loop {
        let n = decompressor.read(&mut buffer).ok()?;

        if n == 0 {
          break;
        }

        if value.len() + n > max {
          return None;
        }

        value.extend_from_slice(&buffer[..n]);
      }

      Some(Cow::Owned(value))
    } else {
      Some(Cow::Borrowed(value))
    }
  }
}

#[cfg(test)]
mod tests {
  //! aus ord `inscription.rs`: Chunking, Parents, Delegate, Pointer (Metadata/Hidden/Properties folgen mit Schritt 2;
  //! `pointer_value` baut per Wallet-Datei und entfaellt)
  use super::*;
  use crate::inscriptions::test_support::*;
  use crate::inscriptions::BROTLI;
  use crate::properties::{Attributes, Properties};

  #[test]
  fn reveal_script_chunks_body() {
    assert_eq!(
      inscription("foo", [])
        .append_reveal_script(Builder::new())
        .instructions()
        .count(),
      7
    );

    assert_eq!(
      inscription("foo", [0; 1])
        .append_reveal_script(Builder::new())
        .instructions()
        .count(),
      8
    );

    assert_eq!(
      inscription("foo", [0; 520])
        .append_reveal_script(Builder::new())
        .instructions()
        .count(),
      8
    );

    assert_eq!(
      inscription("foo", [0; 521])
        .append_reveal_script(Builder::new())
        .instructions()
        .count(),
      9
    );

    assert_eq!(
      inscription("foo", [0; 1040])
        .append_reveal_script(Builder::new())
        .instructions()
        .count(),
      9
    );

    assert_eq!(
      inscription("foo", [0; 1041])
        .append_reveal_script(Builder::new())
        .instructions()
        .count(),
      10
    );
  }

  #[test]
  fn reveal_script_chunks_metadata() {
    assert_eq!(
      Inscription {
        metadata: None,
        ..Default::default()
      }
      .append_reveal_script(Builder::new())
      .instructions()
      .count(),
      4
    );

    assert_eq!(
      Inscription {
        metadata: Some(Vec::new()),
        ..Default::default()
      }
      .append_reveal_script(Builder::new())
      .instructions()
      .count(),
      4
    );

    assert_eq!(
      Inscription {
        metadata: Some(vec![0; 1]),
        ..Default::default()
      }
      .append_reveal_script(Builder::new())
      .instructions()
      .count(),
      6
    );

    assert_eq!(
      Inscription {
        metadata: Some(vec![0; 520]),
        ..Default::default()
      }
      .append_reveal_script(Builder::new())
      .instructions()
      .count(),
      6
    );

    assert_eq!(
      Inscription {
        metadata: Some(vec![0; 521]),
        ..Default::default()
      }
      .append_reveal_script(Builder::new())
      .instructions()
      .count(),
      8
    );
  }

  #[test]
  fn reveal_script_chunks_properties() {
    assert_eq!(
      Inscription {
        properties: None,
        ..Default::default()
      }
      .append_reveal_script(Builder::new())
      .instructions()
      .count(),
      4
    );

    assert_eq!(
      Inscription {
        properties: Some(Vec::new()),
        ..Default::default()
      }
      .append_reveal_script(Builder::new())
      .instructions()
      .count(),
      4
    );

    assert_eq!(
      Inscription {
        properties: Some(vec![0; 1]),
        ..Default::default()
      }
      .append_reveal_script(Builder::new())
      .instructions()
      .count(),
      6
    );

    assert_eq!(
      Inscription {
        properties: Some(vec![0; 520]),
        ..Default::default()
      }
      .append_reveal_script(Builder::new())
      .instructions()
      .count(),
      6
    );

    assert_eq!(
      Inscription {
        properties: Some(vec![0; 521]),
        ..Default::default()
      }
      .append_reveal_script(Builder::new())
      .instructions()
      .count(),
      8
    );
  }

  #[test]
  fn inscription_with_no_parent_field_has_no_parent() {
    assert!(
      Inscription {
        parents: Vec::new(),
        ..Default::default()
      }
      .parents()
      .is_empty()
    );
  }

  #[test]
  fn inscription_with_parent_field_shorter_than_txid_length_has_no_parent() {
    assert!(
      Inscription {
        parents: vec![Vec::new()],
        ..Default::default()
      }
      .parents()
      .is_empty()
    );
  }

  #[test]
  fn inscription_with_parent_field_longer_than_txid_and_index_has_no_parent() {
    assert!(
      Inscription {
        parents: vec![vec![1; 37]],
        ..Default::default()
      }
      .parents()
      .is_empty()
    );
  }

  #[test]
  fn inscription_with_parent_field_index_with_trailing_zeroes_and_fixed_length_has_parent() {
    let mut parent = vec![1; 36];

    parent[35] = 0;

    assert!(
      !Inscription {
        parents: vec![parent],
        ..Default::default()
      }
      .parents()
      .is_empty()
    );
  }

  #[test]
  fn inscription_with_parent_field_index_with_trailing_zeroes_and_variable_length_has_no_parent() {
    let mut parent = vec![1; 35];

    parent[34] = 0;

    assert!(
      Inscription {
        parents: vec![parent],
        ..Default::default()
      }
      .parents()
      .is_empty()
    );
  }

  #[test]
  fn inscription_delegate_txid_is_deserialized_correctly() {
    assert_eq!(
      Inscription {
        delegate: Some(vec![
          0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d, 0x0e,
          0x0f, 0x10, 0x11, 0x12, 0x13, 0x14, 0x15, 0x16, 0x17, 0x18, 0x19, 0x1a, 0x1b, 0x1c, 0x1d,
          0x1e, 0x1f,
        ]),
        ..Default::default()
      }
      .delegate()
      .unwrap()
      .txid,
      crate::inscriptions::inscription_id::txid_from_hex("1f1e1d1c1b1a191817161514131211100f0e0d0c0b0a09080706050403020100").unwrap()
    );
  }

  #[test]
  fn inscription_parent_txid_is_deserialized_correctly() {
    assert_eq!(
      Inscription {
        parents: vec![vec![
          0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d, 0x0e,
          0x0f, 0x10, 0x11, 0x12, 0x13, 0x14, 0x15, 0x16, 0x17, 0x18, 0x19, 0x1a, 0x1b, 0x1c, 0x1d,
          0x1e, 0x1f,
        ]],
        ..Default::default()
      }
      .parents(),
      [
        "1f1e1d1c1b1a191817161514131211100f0e0d0c0b0a09080706050403020100i0"
          .parse()
          .unwrap()
      ],
    );
  }

  #[test]
  fn inscription_parent_with_zero_byte_index_field_is_deserialized_correctly() {
    assert_eq!(
      Inscription {
        parents: vec![vec![1; 32]],
        ..Default::default()
      }
      .parents(),
      [
        "0101010101010101010101010101010101010101010101010101010101010101i0"
          .parse()
          .unwrap()
      ],
    );
  }

  #[test]
  fn inscription_parent_with_one_byte_index_field_is_deserialized_correctly() {
    assert_eq!(
      Inscription {
        parents: vec![vec![
          0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
          0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
          0xff, 0xff, 0x01
        ]],
        ..Default::default()
      }
      .parents(),
      [
        "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffi1"
          .parse()
          .unwrap()
      ],
    );
  }

  #[test]
  fn inscription_parent_with_two_byte_index_field_is_deserialized_correctly() {
    assert_eq!(
      Inscription {
        parents: vec![vec![
          0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
          0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
          0xff, 0xff, 0x01, 0x02
        ]],
        ..Default::default()
      }
      .parents(),
      [
        "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffi513"
          .parse()
          .unwrap()
      ],
    );
  }

  #[test]
  fn inscription_parent_with_three_byte_index_field_is_deserialized_correctly() {
    assert_eq!(
      Inscription {
        parents: vec![vec![
          0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
          0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
          0xff, 0xff, 0x01, 0x02, 0x03
        ]],
        ..Default::default()
      }
      .parents(),
      [
        "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffi197121"
          .parse()
          .unwrap()
      ],
    );
  }

  #[test]
  fn inscription_parent_with_four_byte_index_field_is_deserialized_correctly() {
    assert_eq!(
      Inscription {
        parents: vec![vec![
          0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
          0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
          0xff, 0xff, 0x01, 0x02, 0x03, 0x04,
        ]],
        ..Default::default()
      }
      .parents(),
      [
        "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffi67305985"
          .parse()
          .unwrap()
      ],
    );
  }

  #[test]
  fn inscription_parent_returns_multiple_parents() {
    assert_eq!(
      Inscription {
        parents: vec![
          vec![
            0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
            0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
            0xff, 0xff, 0xff, 0xff, 0x01, 0x02, 0x03, 0x04,
          ],
          vec![
            0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
            0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
            0xff, 0xff, 0xff, 0xff, 0x00, 0x02, 0x03, 0x04,
          ]
        ],
        ..Default::default()
      }
      .parents(),
      [
        "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffi67305985"
          .parse()
          .unwrap(),
        "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffi67305984"
          .parse()
          .unwrap()
      ],
    );
  }

  #[test]
  fn pointer_decode() {
    assert_eq!(
      Inscription {
        pointer: None,
        ..Default::default()
      }
      .pointer(),
      None
    );
    assert_eq!(
      Inscription {
        pointer: Some(vec![0]),
        ..Default::default()
      }
      .pointer(),
      Some(0),
    );
    assert_eq!(
      Inscription {
        pointer: Some(vec![1, 2, 3, 4, 5, 6, 7, 8]),
        ..Default::default()
      }
      .pointer(),
      Some(0x0807060504030201),
    );
    assert_eq!(
      Inscription {
        pointer: Some(vec![1, 2, 3, 4, 5, 6]),
        ..Default::default()
      }
      .pointer(),
      Some(0x0000060504030201),
    );
    assert_eq!(
      Inscription {
        pointer: Some(vec![1, 2, 3, 4, 5, 6, 7, 8, 0, 0, 0, 0, 0]),
        ..Default::default()
      }
      .pointer(),
      Some(0x0807060504030201),
    );
    assert_eq!(
      Inscription {
        pointer: Some(vec![1, 2, 3, 4, 5, 6, 7, 8, 0, 0, 0, 0, 1]),
        ..Default::default()
      }
      .pointer(),
      None,
    );
    assert_eq!(
      Inscription {
        pointer: Some(vec![1, 2, 3, 4, 5, 6, 7, 8, 1]),
        ..Default::default()
      }
      .pointer(),
      None,
    );
  }

  #[test]
  fn metadata_function_decodes_metadata() {
    assert_eq!(
      Inscription {
        metadata: Some(vec![0x44, 0, 1, 2, 3]),
        ..Default::default()
      }
      .metadata()
      .unwrap(),
      ciborium::Value::Bytes(vec![0, 1, 2, 3]),
    );
  }

  #[test]
  fn metadata_function_returns_none_if_no_metadata() {
    assert_eq!(
      Inscription {
        metadata: None,
        ..Default::default()
      }
      .metadata(),
      None,
    );
  }

  #[test]
  fn metadata_function_returns_none_if_metadata_fails_to_parse() {
    assert_eq!(
      Inscription {
        metadata: Some(vec![0x44]),
        ..Default::default()
      }
      .metadata(),
      None,
    );
  }

  #[test]
  fn hidden() {
    #[track_caller]
    fn case(content_type: Option<&str>, body: Option<&str>, expected: bool) {
      assert_eq!(
        Inscription {
          content_type: content_type.map(|content_type| content_type.as_bytes().into()),
          body: body.map(|content_type| content_type.as_bytes().into()),
          ..Default::default()
        }
        .hidden(),
        expected
      );
    }

    case(None, None, true);
    case(Some("foo"), Some(""), true);
    case(Some("text/plain"), None, true);
    case(
      Some("text/plain"),
      Some("The fox jumped. The cow danced."),
      true,
    );
    case(Some("text/plain;charset=utf-8"), Some("foo"), true);
    case(Some("text/plain;charset=cn-big5"), Some("foo"), true);
    case(Some("application/json"), Some("foo"), true);
    case(
      Some("text/markdown"),
      Some("/content/09a8d837ec0bcaec668ecf405e696a16bee5990863659c224ff888fb6f8f45e7i0"),
      true,
    );
    case(
      Some("text/html"),
      Some("/content/09a8d837ec0bcaec668ecf405e696a16bee5990863659c224ff888fb6f8f45e7i0"),
      true,
    );
    case(Some("application/yaml"), Some(""), true);
    case(
      Some("text/html;charset=utf-8"),
      Some("/content/09a8d837ec0bcaec668ecf405e696a16bee5990863659c224ff888fb6f8f45e7i0"),
      true,
    );
    case(
      Some("text/html"),
      Some("  /content/09a8d837ec0bcaec668ecf405e696a16bee5990863659c224ff888fb6f8f45e7i0  \n"),
      true,
    );
    case(
      Some("text/html"),
      Some(
        r#"<body style="background:#F61;color:#fff;"><h1 style="height:100%">bvm.network</h1></body>"#,
      ),
      true,
    );
    case(
      Some("text/html"),
      Some(
        r#"<body style="background:#F61;color:#fff;"><h1 style="height:100%">bvm.network</h1></body>foo"#,
      ),
      true,
    );

    assert!(
      Inscription {
        content_type: Some("text/plain".as_bytes().into()),
        body: Some(b"{\xc3\x28}".as_slice().into()),
        ..Default::default()
      }
      .hidden()
    );

    assert!(
      Inscription {
        content_type: Some("text/html".as_bytes().into()),
        body: Some("hello".as_bytes().into()),
        metaprotocol: Some(Vec::new()),
        ..Default::default()
      }
      .hidden()
    );
  }

  #[test]
  fn properties_cbor_without_properties() {
    assert!(
      Inscription {
        properties: None,
        ..Default::default()
      }
      .properties_cbor()
      .is_none()
    );
  }

  #[test]
  fn properties_cbor_uncompressed() {
    let cbor = minicbor::to_vec(Properties {
      attributes: Attributes {
        title: Some("foo".into()),
        ..Default::default()
      },
      ..Default::default()
    })
    .unwrap();

    assert_eq!(
      Inscription {
        properties: Some(cbor.clone()),
        ..Default::default()
      }
      .properties_cbor()
      .unwrap()
      .into_owned(),
      cbor,
    );
  }

  #[test]
  fn properties_cbor_compressed() {
    let cbor = minicbor::to_vec(Properties {
      attributes: Attributes {
        title: Some("foo".into()),
        ..Default::default()
      },
      ..Default::default()
    })
    .unwrap();

    let compressed = include_bytes!("../../testdata/props-foo.cbor.br").to_vec();
    // die Testdatei ist genau dieses CBOR, mit `brotli -q 11 -w 22` gepackt (ord: CompressorWriter 11/22)
    assert_eq!(cbor, include_bytes!("../../testdata/props-foo.cbor"));

    assert_eq!(
      Inscription {
        properties: Some(compressed),
        property_encoding: Some(BROTLI.into()),
        ..Default::default()
      }
      .properties_cbor()
      .unwrap()
      .into_owned(),
      cbor,
    );
  }

  #[test]
  fn properties_cbor_unknown_encoding() {
    let cbor = minicbor::to_vec(Properties::default()).unwrap();

    assert!(
      Inscription {
        properties: Some(cbor),
        property_encoding: Some("foo".into()),
        ..Default::default()
      }
      .properties_cbor()
      .is_none()
    );
  }

  #[test]
  fn properties_cbor_invalid_brotli() {
    assert!(
      Inscription {
        properties: Some(vec![0, 1, 2, 3]),
        property_encoding: Some(BROTLI.into()),
        ..Default::default()
      }
      .properties_cbor()
      .is_none()
    );
  }

  #[test]
  fn properties_cbor_exceeds_limit() {
    // 4_000_001 Nullen, gepackt
    let compressed = include_bytes!("../../testdata/zeros-4000001.br").to_vec();

    assert!(
      Inscription {
        properties: Some(compressed),
        property_encoding: Some(BROTLI.into()),
        ..Default::default()
      }
      .properties_cbor()
      .is_none()
    );
  }

  #[test]
  fn properties_cbor_exceeds_compression_ratio() {
    let cbor = vec![0u8; 1001];

    let compressed = include_bytes!("../../testdata/zeros-1001.br").to_vec();

    assert!(compressed.len() * MAX_PROPERTIES_COMPRESSION_RATIO < cbor.len());

    assert!(
      Inscription {
        properties: Some(compressed),
        property_encoding: Some(BROTLI.into()),
        ..Default::default()
      }
      .properties_cbor()
      .is_none()
    );
  }
}
