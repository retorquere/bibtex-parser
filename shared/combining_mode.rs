use serde::{Deserialize, Serialize};

/// TeX mode used by both the Unicode table generator and the runtime decoder.
#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
pub(crate) enum Mode {
  /// Interpret the mapping as text.
  Text,
  /// Interpret the mapping as math.
  Math,
}
