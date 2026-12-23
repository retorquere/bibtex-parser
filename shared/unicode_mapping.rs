/// One owned value in the build-generated Unicode lookup table.
///
/// The payload is a sorted Postcard list of `(String, UnicodeMapping)` pairs compressed
/// with raw DEFLATE. `None` means unavailable, while `Some("")` is a valid replacement.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub(crate) struct UnicodeMapping {
  pub(crate) text: Option<String>,
  pub(crate) math: Option<String>,
  pub(crate) combining: Option<String>,
}
