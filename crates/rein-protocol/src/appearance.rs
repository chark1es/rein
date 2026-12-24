//! A colour per computer (ADR-150).
//!
//! The person picks one of a few named colours for each computer. It is
//! stored on that computer's daemon, so every device that connects to it
//! shows the same mark beside its rows and folders, and changes reach
//! connected devices live on the `hosts` topic.

use crate::ts::TS;
use serde::{Deserialize, Serialize};

/// One of the colours a computer can wear.
///
/// A fixed set, not free colour: each is tuned to stay visible on every
/// built-in theme in light and dark, and none is blue, amber, green or red,
/// which mean "you" and the three status states.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum MachineColor {
    /// A neutral grey.
    Graphite,
    /// Blue-green.
    Teal,
    /// Yellow-green.
    Moss,
    /// Purple.
    Violet,
    /// Pink.
    Rose,
    /// Brown-orange.
    Copper,
}

/// This computer's look as other devices see it, saved in
/// `<data_dir>/machine-appearance.json`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct MachineAppearance {
    /// The computer's colour, or `None` for no mark.
    #[serde(default)]
    pub color: Option<MachineColor>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colors_travel_as_snake_case_words() {
        let json = serde_json::to_value(MachineAppearance {
            color: Some(MachineColor::Teal),
        })
        .expect("encode");
        assert_eq!(json, serde_json::json!({ "color": "teal" }));
        let empty: MachineAppearance = serde_json::from_str("{}").expect("decode");
        assert_eq!(empty.color, None);
        assert!(serde_json::from_str::<MachineAppearance>(r##"{"color":"#ff0000"}"##).is_err());
    }
}
