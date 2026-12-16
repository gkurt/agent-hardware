//! The Security Manager's cryptographic functions (Core 5.4, Vol 3 Part H §2.2): AES-128 as
//! `e`, AES-CMAC (RFC 4493), legacy pairing's `c1` and `s1`, and LE Secure Connections' `f4`,
//! `f5`, `f6` and `g2`.
//!
//! The spec writes their values most significant octet first. SMP carries them least
//! significant first, so these functions take and give them in that order, as they travel,
//! and turn them around only for AES. So do the Linux kernel's (net/bluetooth/smp.c), whose
//! self-test vectors the tests use.

use aes::cipher::{BlockEncrypt, KeyInit};
use aes::Aes128;

/// A value in the order SMP sends it, least significant octet first.
fn reversed<const N: usize>(v: &[u8; N]) -> [u8; N] {
    let mut r = *v;
    r.reverse();
    r
}

fn aes(key_msb: &[u8; 16], block_msb: &[u8; 16]) -> [u8; 16] {
    let mut b = (*block_msb).into();
    Aes128::new(&(*key_msb).into()).encrypt_block(&mut b);
    b.into()
}

/// The security function `e` (§2.2.1): AES-128 encryption of `plaintext` with `key`.
pub fn e(key: &[u8; 16], plaintext: &[u8; 16]) -> [u8; 16] {
    reversed(&aes(&reversed(key), &reversed(plaintext)))
}

/// AES-CMAC (RFC 4493), on values most significant octet first, as the RFC writes them.
pub fn cmac_msb(key: &[u8; 16], message: &[u8]) -> [u8; 16] {
    // The subkeys: L = AES(K, 0), then doubled in GF(2^128) (§2.3).
    let double = |v: [u8; 16]| {
        let mut out = [0u8; 16];
        for i in 0..16 {
            out[i] = v[i] << 1 | v.get(i + 1).map_or(0, |n| n >> 7);
        }
        if v[0] & 0x80 != 0 {
            out[15] ^= 0x87;
        }
        out
    };
    let k1 = double(aes(key, &[0; 16]));
    let k2 = double(k1);
    let blocks = message.len().div_ceil(16).max(1);
    let complete = !message.is_empty() && message.len() % 16 == 0;
    let mut last = [0u8; 16];
    let tail = &message[(blocks - 1) * 16..];
    last[..tail.len()].copy_from_slice(tail);
    let subkey = if complete {
        k1
    } else {
        last[tail.len()] = 0x80;
        k2
    };
    let mut x = [0u8; 16];
    for i in 0..blocks {
        let block: [u8; 16] = if i == blocks - 1 {
            std::array::from_fn(|j| last[j] ^ subkey[j])
        } else {
            message[i * 16..i * 16 + 16].try_into().expect("16 octets")
        };
        x = aes(key, &std::array::from_fn(|j| x[j] ^ block[j]));
    }
    x
}

/// AES-CMAC on SMP-ordered values: the message as the octets it is built of, least significant
/// first, as §2.2.5 on lays them out.
fn cmac(key: &[u8; 16], message: &[u8]) -> [u8; 16] {
    let m: Vec<u8> = message.iter().rev().copied().collect();
    reversed(&cmac_msb(&reversed(key), &m))
}

fn xor(a: &[u8; 16], b: &[u8; 16]) -> [u8; 16] {
    std::array::from_fn(|i| a[i] ^ b[i])
}

/// Legacy pairing's confirm value (§2.2.3). `preq` and `pres` are the Pairing Request and
/// Response PDUs as sent; `ia` and `ra` the initiator's and responder's addresses, with their
/// types `iat` and `rat` (1 random, 0 public).
#[allow(clippy::too_many_arguments)]
pub fn c1(
    k: &[u8; 16],
    r: &[u8; 16],
    preq: &[u8; 7],
    pres: &[u8; 7],
    iat: u8,
    ia: &[u8; 6],
    rat: u8,
    ra: &[u8; 6],
) -> [u8; 16] {
    // p1 = pres || preq || rat' || iat', p2 = padding || ia || ra, most significant first.
    let mut p1 = [0u8; 16];
    p1[0] = iat;
    p1[1] = rat;
    p1[2..9].copy_from_slice(preq);
    p1[9..16].copy_from_slice(pres);
    let mut p2 = [0u8; 16];
    p2[..6].copy_from_slice(ra);
    p2[6..12].copy_from_slice(ia);
    e(k, &xor(&e(k, &xor(r, &p1)), &p2))
}

/// Legacy pairing's Short Term Key (§2.2.4): the low halves of the responder's `r1` and the
/// initiator's `r2`.
pub fn s1(k: &[u8; 16], r1: &[u8; 16], r2: &[u8; 16]) -> [u8; 16] {
    let mut r = [0u8; 16];
    r[..8].copy_from_slice(&r2[..8]);
    r[8..].copy_from_slice(&r1[..8]);
    e(k, &r)
}

/// LE Secure Connections' confirm value (§2.2.6), of public key X coordinates `u` and `v`.
pub fn f4(u: &[u8; 32], v: &[u8; 32], x: &[u8; 16], z: u8) -> [u8; 16] {
    let mut m = vec![z];
    m.extend_from_slice(v);
    m.extend_from_slice(u);
    cmac(x, &m)
}

/// LE Secure Connections' key generation (§2.2.7): the MacKey and the LTK, from the DHKey `w`,
/// the nonces and the 7-octet addresses (the address, then its type).
pub fn f5(
    w: &[u8; 32],
    n1: &[u8; 16],
    n2: &[u8; 16],
    a1: &[u8; 7],
    a2: &[u8; 7],
) -> ([u8; 16], [u8; 16]) {
    const SALT: [u8; 16] = [
        0xbe, 0x83, 0x60, 0x5a, 0xdb, 0x0b, 0x37, 0x60, 0x38, 0xa5, 0xf5, 0xaa, 0x91, 0x83, 0x88,
        0x6c,
    ];
    let t = cmac(&SALT, w);
    // Length (256), A2, A1, N2, N1, keyID "btle", Counter.
    let mut m = vec![0x00, 0x01];
    m.extend_from_slice(a2);
    m.extend_from_slice(a1);
    m.extend_from_slice(n2);
    m.extend_from_slice(n1);
    m.extend_from_slice(&[0x65, 0x6c, 0x74, 0x62]);
    m.push(0);
    let mac_key = cmac(&t, &m);
    m[52] = 1;
    (mac_key, cmac(&t, &m))
}

/// LE Secure Connections' check value (§2.2.8).
#[allow(clippy::too_many_arguments)]
pub fn f6(
    w: &[u8; 16],
    n1: &[u8; 16],
    n2: &[u8; 16],
    r: &[u8; 16],
    io_cap: &[u8; 3],
    a1: &[u8; 7],
    a2: &[u8; 7],
) -> [u8; 16] {
    let mut m = Vec::with_capacity(65);
    m.extend_from_slice(a2);
    m.extend_from_slice(a1);
    m.extend_from_slice(io_cap);
    m.extend_from_slice(r);
    m.extend_from_slice(n2);
    m.extend_from_slice(n1);
    cmac(w, &m)
}

/// LE Secure Connections' numeric comparison value (§2.2.9): six decimal digits.
pub fn g2(u: &[u8; 32], v: &[u8; 32], x: &[u8; 16], y: &[u8; 16]) -> u32 {
    let mut m = Vec::with_capacity(80);
    m.extend_from_slice(y);
    m.extend_from_slice(v);
    m.extend_from_slice(u);
    let r = cmac(x, &m);
    u32::from_le_bytes([r[0], r[1], r[2], r[3]]) % 1_000_000
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex<const N: usize>(s: &str) -> [u8; N] {
        let v: Vec<u8> = s
            .split_whitespace()
            .map(|b| u8::from_str_radix(b, 16).unwrap())
            .collect();
        let mut out = [0u8; N];
        out[..v.len()].copy_from_slice(&v);
        out
    }

    #[test]
    fn cmac_matches_rfc_4493() {
        let k = hex::<16>("2b 7e 15 16 28 ae d2 a6 ab f7 15 88 09 cf 4f 3c");
        assert_eq!(
            cmac_msb(&k, &[]),
            hex::<16>("bb 1d 69 29 e9 59 37 28 7f a3 7d 12 9b 75 67 46")
        );
        let m = hex::<16>("6b c1 be e2 2e 40 9f 96 e9 3d 7e 11 73 93 17 2a");
        assert_eq!(
            cmac_msb(&k, &m),
            hex::<16>("07 0a 16 b4 6b 4d 41 44 f7 9b dd 9d d0 4a 28 7c")
        );
        let m40 = hex::<40>("6b c1 be e2 2e 40 9f 96 e9 3d 7e 11 73 93 17 2a ae 2d 8a 57 1e 03 ac 9c 9e b7 6f ac 45 af 8e 51 30 c8 1c 46 a3 5c e4 11");
        assert_eq!(
            cmac_msb(&k, &m40),
            hex::<16>("df a6 67 47 de 9a e6 30 30 ca 32 61 14 97 c8 27")
        );
    }

    // The rest are the Linux kernel's self-test vectors (net/bluetooth/smp.c), in SMP's order.

    #[test]
    fn legacy_pairing() {
        let k = [0u8; 16];
        let r = hex::<16>("e0 2e 70 c6 4e 27 88 63 0e 6f ad 56 21 d5 83 57");
        let preq = hex::<7>("01 01 00 00 10 07 07");
        let pres = hex::<7>("02 03 00 00 08 00 05");
        let (ia, ra) = (hex::<6>("a6 a5 a4 a3 a2 a1"), hex::<6>("b6 b5 b4 b3 b2 b1"));
        assert_eq!(
            c1(&k, &r, &preq, &pres, 1, &ia, 0, &ra),
            hex::<16>("86 3b f1 be c5 4d a7 d2 ea 88 89 87 ef 3f 1e 1e")
        );
        let (r1, r2) = (
            hex::<16>("88 77 66 55 44 33 22 11"),
            hex::<16>("00 ff ee dd cc bb aa 99"),
        );
        assert_eq!(
            s1(&k, &r1, &r2),
            hex::<16>("62 a0 6d 79 ae 16 42 5b 9b f4 b0 e8 f0 e1 1f 9a")
        );
    }

    const U: &str = "e6 9d 35 0e 48 01 03 cc db fd f4 ac 11 91 f4 ef b9 a5 f9 e9 a7 83 2c 5e 2c be 97 f2 d2 03 b0 20";
    const V: &str = "fd c5 7f f4 49 dd 4f 6b fb 7c 9d f1 c2 9a cb 59 2a e7 d4 ee fb fc 0a 90 9a bb f6 32 3d 8b 18 55";
    const N1: &str = "ab ae 2b 71 ec b2 ff ff 3e 73 77 d1 54 84 cb d5";
    const N2: &str = "cf c4 3d ff f7 83 65 21 6e 5f a7 25 cc e7 e8 a6";
    const A1: &str = "ce bf 37 37 12 56 00";
    const A2: &str = "c1 cf 2d 70 13 a7 00";

    #[test]
    fn secure_connections() {
        assert_eq!(
            f4(&hex(U), &hex(V), &hex(N1), 0),
            hex::<16>("2d 87 74 a9 be a1 ed f1 1c bd a9 07 f1 16 c9 f2")
        );
        let w = hex::<32>("98 a6 bf 73 f3 34 8d 86 f1 66 f8 b4 13 6b 79 99 9b 7d 39 0a a6 10 10 34 05 ad c8 57 a3 34 02 ec");
        let (mac_key, ltk) = f5(&w, &hex(N1), &hex(N2), &hex(A1), &hex(A2));
        assert_eq!(
            mac_key,
            hex::<16>("20 6e 63 ce 20 6a 3f fd 02 4a 08 a1 76 f1 65 29")
        );
        assert_eq!(
            ltk,
            hex::<16>("38 0a 75 94 b5 22 05 98 23 cd d7 69 11 79 86 69")
        );
        let r = hex::<16>("c8 0f 2d 0c d2 42 da 08 54 bb 53 b4 3b 34 a3 12");
        assert_eq!(
            f6(
                &mac_key,
                &hex(N1),
                &hex(N2),
                &r,
                &hex("02 01 01"),
                &hex(A1),
                &hex(A2)
            ),
            hex::<16>("61 8f 95 da 09 0b 6c d2 c5 e8 d0 9c 98 73 c4 e3")
        );
        assert_eq!(
            g2(&hex(U), &hex(V), &hex(N1), &hex(N2)),
            0x2f9ed5ba % 1_000_000
        );
    }
}
