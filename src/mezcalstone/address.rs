//! Address handling on both sides of a priced mint.
//!
//! * `script_address` is what Bitcoin Core prints as `scriptPubKey.address`,
//!   the string the canonical indexer keys every output by.
//! * `is_valid_pay_to` is bitcoinjs-lib 6.1.7 `address.toOutputScript`, the
//!   check an etching's `pay_to` must pass. The two are deliberately separate:
//!   a `pay_to` is stored and later compared as a *string*, so an address that
//!   validates but is not in Core's canonical spelling (upper-case bech32, for
//!   one) etches fine and can then never be paid.

use bitcoin::secp256k1::XOnlyPublicKey;
use bitcoin::{Address, Network, Script};

/// Core's `address` for an output script; `None` for the scripts it prints
/// without one (OP_RETURN, bare pubkey and multisig, anything nonstandard).
pub fn script_address(script: &Script, network: Network) -> Option<String> {
    Address::from_script(script, network).ok().map(|a| a.to_string())
}

struct Params {
    p2pkh: u8,
    p2sh: u8,
    hrp: &'static str,
}

fn params(network: Network) -> Params {
    match network {
        Network::Bitcoin => Params { p2pkh: 0x00, p2sh: 0x05, hrp: "bc" },
        Network::Regtest => Params { p2pkh: 0x6f, p2sh: 0xc4, hrp: "bcrt" },
        _ => Params { p2pkh: 0x6f, p2sh: 0xc4, hrp: "tb" },
    }
}

const CHARSET: &[u8; 32] = b"qpzry9x8gf2tvdw0s3jn54khce6mua7l";
const BECH32_CONST: u32 = 1;
const BECH32M_CONST: u32 = 0x2bc8_30a3;

fn polymod_step(pre: u32) -> u32 {
    let b = pre >> 25;
    ((pre & 0x1ff_ffff) << 5)
        ^ (if b & 1 != 0 { 0x3b6a_57b2 } else { 0 })
        ^ (if b & 2 != 0 { 0x2650_8e6d } else { 0 })
        ^ (if b & 4 != 0 { 0x1ea1_19fa } else { 0 })
        ^ (if b & 8 != 0 { 0x3d42_33dd } else { 0 })
        ^ (if b & 16 != 0 { 0x2a14_62b3 } else { 0 })
}

/// `bech32@2.0.0` decode: `(prefix, words, checksum constant)`.
fn bech32_decode(s: &str) -> Option<(String, Vec<u8>, u32)> {
    if s.len() < 8 || s.len() > 90 || !s.is_ascii() {
        return None;
    }
    let lowered = s.to_ascii_lowercase();
    if s != lowered && s != s.to_ascii_uppercase() {
        return None; // mixed case
    }
    let split = lowered.rfind('1')?;
    if split == 0 {
        return None;
    }
    let (prefix, data) = (&lowered[..split], &lowered[split + 1..]);
    if data.len() < 6 {
        return None;
    }
    let mut chk: u32 = 1;
    for c in prefix.bytes() {
        if !(33..=126).contains(&c) {
            return None;
        }
        chk = polymod_step(chk) ^ (c as u32 >> 5);
    }
    chk = polymod_step(chk);
    for c in prefix.bytes() {
        chk = polymod_step(chk) ^ (c as u32 & 0x1f);
    }
    let mut words = Vec::with_capacity(data.len());
    for c in data.bytes() {
        let v = CHARSET.iter().position(|x| *x == c)? as u8;
        chk = polymod_step(chk) ^ v as u32;
        words.push(v);
    }
    words.truncate(words.len() - 6);
    Some((prefix.to_string(), words, chk))
}

/// `bech32.fromWords`: 5-bit groups to bytes, rejecting bad padding.
fn from_words(words: &[u8]) -> Option<Vec<u8>> {
    let (mut acc, mut bits) = (0u32, 0u32);
    let mut out = Vec::with_capacity(words.len() * 5 / 8);
    for w in words {
        acc = (acc << 5) | *w as u32;
        bits += 5;
        while bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
        acc &= (1 << bits) - 1;
    }
    if bits >= 5 || acc != 0 {
        return None; // excess or non-zero padding
    }
    Some(out)
}

/// Whether bitcoinjs would turn `addr` into an output script on `network`.
pub fn is_valid_pay_to(addr: &str, network: Network) -> bool {
    let p = params(network);

    // A string that base58check-decodes to a 21-byte payload is judged as
    // base58 and nothing else.
    if let Ok(payload) = bitcoin::base58::decode_check(addr) {
        if payload.len() == 21 {
            return payload[0] == p.p2pkh || payload[0] == p.p2sh;
        }
    }

    let Some((prefix, words, chk)) = bech32_decode(addr) else {
        return false;
    };
    let Some((&version, program)) = words.split_first() else {
        return false;
    };
    // Version 0 must be bech32, every other version bech32m.
    let expected = if version == 0 { BECH32_CONST } else { BECH32M_CONST };
    if chk != expected {
        return false;
    }
    let Some(data) = from_words(program) else {
        return false;
    };
    if prefix != p.hrp {
        return false;
    }
    match version {
        0 => data.len() == 20 || data.len() == 32,
        // p2tr additionally requires the key to be a point on the curve.
        1 => data.len() == 32 && XOnlyPublicKey::from_slice(&data).is_ok(),
        // "future segwit" outputs are only accepted on mainnet.
        2..=16 => (2..=40).contains(&data.len()) && p.hrp == "bc",
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pay_to() {
        let n = Network::Bitcoin;
        for ok in [
            "bc1qvn6ecmzd42ksa252tntu9yw358yhujcznq9zxs",
            "bc1p4lx6cglvzxu5wnylfp2kg9aevlf477eg2vrq6wreyuzcznur5kaq7unfr4",
            "BC1QVN6ECMZD42KSA252TNTU9YW358YHUJCZNQ9ZXS",
            "1FWQiwK27EnGXb6BiBMRLJvunJQZZPMcGd",
            "3J98t1WpEZ73CNmQviecrnyiWrnqRhWNLy",
            "bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4",
        ] {
            assert!(is_valid_pay_to(ok, n), "{ok}");
        }
        for bad in [
            "",
            "bc1qvn6ecmzd42ksa252tntu9yw358yhujcznq9zxt",
            "Bc1qvn6ecmzd42ksa252tntu9yw358yhujcznq9zxs",
            "tb1qw508d6qejxtdg4y5r3zarvary0c5xw7kxpjzsx",
            "bcrt1pxya87gu5jnde0x72hp2l84tur62jl7yhkwnf7yc2hwgk2rnx9t2q6natl2",
            "mipcBbFg9gMiCh81Kj8tqqdgoZub1ZJRfn",
            "bc1pfeessrawgf", // v1 but not 32 bytes: bitcoinjs has no script for it
            "not an address",
        ] {
            assert!(!is_valid_pay_to(bad, n), "{bad}");
        }
    }

    #[test]
    fn core_addresses() {
        let n = Network::Bitcoin;
        let s = |h: &str| bitcoin::ScriptBuf::from_hex(h).unwrap();
        assert_eq!(
            script_address(&s("001464f59c6c4daaad0eaa8a5cd7c291d1a1c97e4b02"), n).as_deref(),
            Some("bc1qvn6ecmzd42ksa252tntu9yw358yhujcznq9zxs")
        );
        assert_eq!(script_address(&s("51024e73"), n).as_deref(), Some("bc1pfeessrawgf"));
        assert_eq!(script_address(&s("6a026869"), n), None);
        // bare pubkey: Core prints no address
        assert_eq!(
            script_address(
                &s("2102f9308a019258c31049344f85f89d5229b531c845836f99b08601f113bce036f9ac"),
                n
            ),
            None
        );
    }
}
