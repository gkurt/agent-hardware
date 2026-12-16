//! Where each earbud of a pair is: in an ear, out of it, or in the charging case.

use crate::{Error, Result};
use serde::Serialize;

/// Where one earbud is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum EarState {
    In,
    Out,
    Case,
}

impl EarState {
    pub fn parse(input: &str) -> Result<Self> {
        match input.trim().to_ascii_lowercase().as_str() {
            "in" => Ok(EarState::In),
            "out" => Ok(EarState::Out),
            "case" => Ok(EarState::Case),
            other => Err(Error::invalid(format!(
                "unknown earbud position '{other}' (expected in, out or case)"
            ))),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum EarSide {
    Left,
    Right,
}

impl EarSide {
    pub fn parse(input: &str) -> Result<Self> {
        match input.trim().to_ascii_lowercase().as_str() {
            "left" => Ok(EarSide::Left),
            "right" => Ok(EarSide::Right),
            other => Err(Error::invalid(format!(
                "unknown earbud '{other}' (expected left or right)"
            ))),
        }
    }
}

/// A pair of earbuds that know where they are (`plug headset --via bluetooth --ear-detection`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Wear {
    pub left: EarState,
    pub right: EarState,
    /// The earbud whose microphone is in use, which the pair reports first.
    pub primary: EarSide,
}

impl Default for Wear {
    /// Both worn, as earbuds someone listens to are.
    fn default() -> Self {
        Wear {
            left: EarState::In,
            right: EarState::In,
            primary: EarSide::Left,
        }
    }
}

impl Wear {
    /// The pair once `side`, or both without one, is at `to`. The other earbud becomes the
    /// primary when the primary leaves an ear and the other is still in one.
    pub fn with(mut self, side: Option<EarSide>, to: EarState) -> Self {
        if side != Some(EarSide::Right) {
            self.left = to;
        }
        if side != Some(EarSide::Left) {
            self.right = to;
        }
        let [(_, first), (other, second)] = self.ordered();
        if first != EarState::In && second == EarState::In {
            self.primary = other;
        }
        self
    }

    /// Each earbud and where it is, the primary first.
    pub fn ordered(&self) -> [(EarSide, EarState); 2] {
        let (left, right) = ((EarSide::Left, self.left), (EarSide::Right, self.right));
        match self.primary {
            EarSide::Left => [left, right],
            EarSide::Right => [right, left],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_worn_earbud_becomes_the_primary() {
        let w = Wear::default().with(Some(EarSide::Left), EarState::Case);
        assert_eq!(
            w,
            Wear {
                left: EarState::Case,
                right: EarState::In,
                primary: EarSide::Right
            }
        );
        // It stays the primary until it leaves an ear while the other is in one.
        assert_eq!(
            w.with(Some(EarSide::Left), EarState::In).primary,
            EarSide::Right
        );
        let out = w.with(None, EarState::Out);
        assert_eq!(
            (out.left, out.right, out.primary),
            (EarState::Out, EarState::Out, EarSide::Right)
        );
        assert!(EarState::parse("on").is_err());
        assert!(EarSide::parse("both").is_err());
    }
}
