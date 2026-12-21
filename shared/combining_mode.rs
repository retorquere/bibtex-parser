use serde::{Deserialize, Serialize};

/// TeX mode shared by the Unicode table generator and runtime decoder.
#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
pub(crate) enum Mode {
  Text,
  Math,
}
