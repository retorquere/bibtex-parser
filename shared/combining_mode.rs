use serde::{Deserialize, Serialize};

/// TeX mode used by both the Unicode table generator and the runtime decoder.
///
/// JSON/JS serialization uses lowercase names so exported recipes match the
/// JavaScript `OutputMode` values. Postcard encodes variant indices, so the
/// rename does not alter the binary wire format.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Mode {
  /// Interpret the mapping as text.
  Text,
  /// Interpret the mapping as math.
  Math,
}
