//! Smart cards: a reader with a PIV card in it.

use crate::{Error, Result};

/// The PIN a PIV card ships with (NIST SP 800-73-4 leaves it to the issuer; every vendor's
/// test cards and YubiKeys use this one).
pub const DEFAULT_CARD_PIN: &str = "123456";

/// The key a card makes for itself (SP 800-78-4 table 6-2 names both).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CardAlgorithm {
    /// ECC curve P-256: what OpenSC, browsers and SSH take, and the smaller certificate.
    #[default]
    P256,
    /// RSA with a 2048-bit modulus: Windows' in-box PIV minidriver reads only RSA keys from
    /// a card's certificates, so CNG, certutil and Windows logins need this one.
    Rsa2048,
}

impl CardAlgorithm {
    pub fn parse(s: &str) -> Result<CardAlgorithm> {
        match s.to_ascii_lowercase().as_str() {
            "p256" | "p-256" | "ecc" => Ok(CardAlgorithm::P256),
            "rsa2048" | "rsa-2048" | "rsa" => Ok(CardAlgorithm::Rsa2048),
            other => Err(Error::invalid(format!(
                "unknown card algorithm {other:?}: use p256 or rsa2048"
            ))),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            CardAlgorithm::P256 => "p256",
            CardAlgorithm::Rsa2048 => "rsa2048",
        }
    }
}

/// A smart card's settings at plug time.
#[derive(Debug, Clone)]
pub struct CardSpec {
    /// The card's PIN: 6 to 8 digits (SP 800-73-4 §2.4.3).
    pub pin: String,
    /// A certificate (DER) and its private key (DER: PKCS #8, or SEC1 for P-256, or PKCS #1
    /// for RSA-2048) for the card's authentication slot; `None` makes a new key and a
    /// self-signed certificate.
    pub identity: Option<(Vec<u8>, Vec<u8>)>,
    /// The key the card makes when `identity` is `None`; an imported key brings its own.
    pub algorithm: CardAlgorithm,
    /// The certificate's common name when the card makes its own.
    pub subject: String,
}

impl Default for CardSpec {
    fn default() -> Self {
        CardSpec {
            pin: DEFAULT_CARD_PIN.to_string(),
            identity: None,
            algorithm: CardAlgorithm::default(),
            subject: "agent-hardware".into(),
        }
    }
}

/// Check a PIV PIN: 6 to 8 digits.
pub fn check_card_pin(pin: &str) -> Result<()> {
    if (6..=8).contains(&pin.len()) && pin.bytes().all(|b| b.is_ascii_digit()) {
        Ok(())
    } else {
        Err(Error::invalid("a PIV PIN is 6 to 8 digits"))
    }
}

/// The DER inside the first PEM block whose label is one of `labels` (RFC 7468), or the input
/// itself if it is not PEM (already DER).
pub fn pem_or_der(input: &[u8], labels: &[&str]) -> Result<Vec<u8>> {
    let Ok(text) = std::str::from_utf8(input) else {
        return Ok(input.to_vec());
    };
    if !text.contains("-----BEGIN ") {
        return Ok(input.to_vec());
    }
    for label in labels {
        let begin = format!("-----BEGIN {label}-----");
        let end = format!("-----END {label}-----");
        if let Some(start) = text.find(&begin) {
            let body = &text[start + begin.len()..];
            let stop = body
                .find(&end)
                .ok_or_else(|| Error::invalid(format!("the {label} block has no END line")))?;
            return base64(&body[..stop])
                .ok_or_else(|| Error::invalid(format!("the {label} block is not valid base64")));
        }
    }
    Err(Error::invalid(format!(
        "no {} block in the PEM file",
        labels.join(" or ")
    )))
}

/// Decode standard base64, ignoring whitespace.
fn base64(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in text.bytes().filter(|c| !c.is_ascii_whitespace()) {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            _ => return None,
        };
        acc = (acc << 6) | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pins_and_pem() {
        assert!(check_card_pin("123456").is_ok());
        assert!(check_card_pin("12345").is_err());
        assert!(check_card_pin("12345a").is_err());
        let pem = b"junk\n-----BEGIN CERTIFICATE-----\nAAEC\nAw==\n-----END CERTIFICATE-----\n";
        assert_eq!(pem_or_der(pem, &["CERTIFICATE"]).unwrap(), vec![0, 1, 2, 3]);
        assert_eq!(
            pem_or_der(&[0x30, 0x00], &["CERTIFICATE"]).unwrap(),
            vec![0x30, 0x00]
        );
        assert!(pem_or_der(pem, &["PRIVATE KEY"]).is_err());
        assert_eq!(
            CardAlgorithm::parse("RSA2048").unwrap(),
            CardAlgorithm::Rsa2048
        );
        assert!(CardAlgorithm::parse("rsa4096").is_err());
    }
}
