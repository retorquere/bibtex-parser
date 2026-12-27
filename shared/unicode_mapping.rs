/// One owned value in the Unicode lookup table generated during the build.
///
/// The encoded table is a sorted list of keys and mappings, serialized with Postcard and
/// compressed with raw DEFLATE. Each field is optional: `None` means no mapping exists, while
/// `Some("")` means the character maps to an empty string.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub(crate) struct UnicodeMapping {
  pub(crate) text: Option<String>,
  pub(crate) math: Option<String>,
  pub(crate) combining: Option<String>,
}
