//! TEST KEY, never trust. A software stand-in for a security key, for
//! tests only: it signs `SSHSIG` approvals in the
//! `sk-ecdsa-sha2-nistp256@openssh.com` format with any flags the test
//! asks for, so the ECDSA-SK path through `ssh-keygen -Y verify` and the
//! whole sender can be exercised without a Mac.
//!
//! It also documents a limit (#326): the format says nothing about where
//! the private key lives. A program holding a P-256 key can make a
//! signature that passes every check this crate makes, user-presence flag
//! included, because the flag is a byte the signer chooses. Hardware
//! backing is a property of how the owner's key was made, and is not
//! checked here.
//!
//! The private scalar is derived from a fixed public string, so anyone can
//! rebuild it: it is a throwaway test key and must never be listed in a
//! real allowed-signers file.
//!
//! Plain, slow, not constant-time P-256 arithmetic (SEC 2, section 2.4.2;
//! FIPS 186-4 ECDSA). Signatures follow OpenSSH's `PROTOCOL.sshsig` and
//! `PROTOCOL.u2f` (<https://github.com/openssh/openssh-portable>).

use std::cmp::Ordering;

use sha2::{Digest as _, Sha256, Sha512};

use crate::hex;
use crate::sshsig::{synthetic, REQUIRED_KEY_TYPE};

/// The string the throwaway key is derived from.
const TEST_KEY_SEED: &[u8] = b"sawbones-serial-send TEST KEY, never trust";

/// 256-bit unsigned integer, little-endian 64-bit limbs.
type U256 = [u64; 4];

fn from_hex(text: &str) -> U256 {
    let b: [u8; 32] = hex::decode_fixed::<32>(text).unwrap();
    from_be(&b)
}

fn from_be(b: &[u8; 32]) -> U256 {
    let mut out = [0u64; 4];
    for (i, limb) in out.iter_mut().enumerate() {
        let start = 32 - 8 * (i + 1);
        *limb = u64::from_be_bytes(b[start..start + 8].try_into().unwrap());
    }
    out
}

fn to_be(a: &U256) -> [u8; 32] {
    let mut out = [0u8; 32];
    for (i, limb) in a.iter().enumerate() {
        let start = 32 - 8 * (i + 1);
        out[start..start + 8].copy_from_slice(&limb.to_be_bytes());
    }
    out
}

fn cmp(a: &U256, b: &U256) -> Ordering {
    for i in (0..4).rev() {
        match a[i].cmp(&b[i]) {
            Ordering::Equal => continue,
            other => return other,
        }
    }
    Ordering::Equal
}

fn is_zero(a: &U256) -> bool {
    a.iter().all(|&l| l == 0)
}

fn add(a: &U256, b: &U256) -> (U256, bool) {
    let mut out = [0u64; 4];
    let mut carry = false;
    for i in 0..4 {
        let (s1, c1) = a[i].overflowing_add(b[i]);
        let (s2, c2) = s1.overflowing_add(u64::from(carry));
        out[i] = s2;
        carry = c1 || c2;
    }
    (out, carry)
}

fn sub(a: &U256, b: &U256) -> (U256, bool) {
    let mut out = [0u64; 4];
    let mut borrow = false;
    for i in 0..4 {
        let (d1, b1) = a[i].overflowing_sub(b[i]);
        let (d2, b2) = d1.overflowing_sub(u64::from(borrow));
        out[i] = d2;
        borrow = b1 || b2;
    }
    (out, borrow)
}

fn add_mod(a: &U256, b: &U256, m: &U256) -> U256 {
    let (s, carry) = add(a, b);
    if carry || cmp(&s, m) != Ordering::Less {
        sub(&s, m).0
    } else {
        s
    }
}

fn sub_mod(a: &U256, b: &U256, m: &U256) -> U256 {
    let (d, borrow) = sub(a, b);
    if borrow {
        add(&d, m).0
    } else {
        d
    }
}

/// `a * b mod m`, for `a, b < m`: schoolbook product, then bit-by-bit
/// long division.
fn mul_mod(a: &U256, b: &U256, m: &U256) -> U256 {
    let mut wide = [0u64; 8];
    for i in 0..4 {
        let mut carry: u128 = 0;
        for j in 0..4 {
            let t = u128::from(a[i]) * u128::from(b[j]) + u128::from(wide[i + j]) + carry;
            wide[i + j] = t as u64;
            carry = t >> 64;
        }
        wide[i + 4] = carry as u64;
    }
    let mut r: U256 = [0; 4];
    for bit in (0..512).rev() {
        let top = r[3] >> 63 == 1;
        r = [
            (r[0] << 1) | ((wide[bit / 64] >> (bit % 64)) & 1),
            (r[1] << 1) | (r[0] >> 63),
            (r[2] << 1) | (r[1] >> 63),
            (r[3] << 1) | (r[2] >> 63),
        ];
        if top || cmp(&r, m) != Ordering::Less {
            r = sub(&r, m).0;
        }
    }
    r
}

fn reduce(a: &U256, m: &U256) -> U256 {
    // Only for `a < 2m`, which holds for every use here (P-256's p and n
    // are both above 2^255).
    if cmp(a, m) != Ordering::Less {
        sub(a, m).0
    } else {
        *a
    }
}

/// `a^-1 mod m` for prime `m` (Fermat).
fn inv_mod(a: &U256, m: &U256) -> U256 {
    let e = sub(m, &[2, 0, 0, 0]).0;
    let mut result: U256 = [1, 0, 0, 0];
    for bit in (0..256).rev() {
        result = mul_mod(&result, &result, m);
        if (e[bit / 64] >> (bit % 64)) & 1 == 1 {
            result = mul_mod(&result, a, m);
        }
    }
    result
}

struct Curve {
    p: U256,
    n: U256,
    gx: U256,
    gy: U256,
}

fn p256() -> Curve {
    Curve {
        p: from_hex("ffffffff00000001000000000000000000000000ffffffffffffffffffffffff"),
        n: from_hex("ffffffff00000000ffffffffffffffffbce6faada7179e84f3b9cac2fc632551"),
        gx: from_hex("6b17d1f2e12c4247f8bce6e563a440f277037d812deb33a0f4a13945d898c296"),
        gy: from_hex("4fe342e2fe1a7f9b8ee7eb4a7c0f9e162bce33576b315ececbb6406837bf51f5"),
    }
}

/// A point in Jacobian coordinates (never the point at infinity here).
#[derive(Clone, Copy)]
struct Jac {
    x: U256,
    y: U256,
    z: U256,
}

impl Curve {
    fn m(&self, a: &U256, b: &U256) -> U256 {
        mul_mod(a, b, &self.p)
    }
    fn a(&self, a: &U256, b: &U256) -> U256 {
        add_mod(a, b, &self.p)
    }
    fn s(&self, a: &U256, b: &U256) -> U256 {
        sub_mod(a, b, &self.p)
    }

    /// Doubling for a = -3 ("dbl-2001-b").
    fn double(&self, q: &Jac) -> Jac {
        let delta = self.m(&q.z, &q.z);
        let gamma = self.m(&q.y, &q.y);
        let beta = self.m(&q.x, &gamma);
        let t = self.m(&self.s(&q.x, &delta), &self.a(&q.x, &delta));
        let alpha = self.a(&self.a(&t, &t), &t);
        let beta4 = self.a(&self.a(&beta, &beta), &self.a(&beta, &beta));
        let beta8 = self.a(&beta4, &beta4);
        let x3 = self.s(&self.m(&alpha, &alpha), &beta8);
        let yz = self.a(&q.y, &q.z);
        let z3 = self.s(&self.s(&self.m(&yz, &yz), &gamma), &delta);
        let g2 = self.m(&gamma, &gamma);
        let g4 = self.a(&g2, &g2);
        let g8 = self.a(&self.a(&g4, &g4), &self.a(&g4, &g4));
        let y3 = self.s(&self.m(&alpha, &self.s(&beta4, &x3)), &g8);
        Jac {
            x: x3,
            y: y3,
            z: z3,
        }
    }

    /// Jacobian plus affine ("madd-2007-bl"). Panics on the special cases
    /// (equal or opposite points), which a fixed test key never meets.
    fn add_affine(&self, q: &Jac, x2: &U256, y2: &U256) -> Jac {
        let z1z1 = self.m(&q.z, &q.z);
        let u2 = self.m(x2, &z1z1);
        let s2 = self.m(&self.m(y2, &q.z), &z1z1);
        let h = self.s(&u2, &q.x);
        assert!(!is_zero(&h), "test signer met a special case");
        let hh = self.m(&h, &h);
        let i = self.a(&self.a(&hh, &hh), &self.a(&hh, &hh));
        let j = self.m(&h, &i);
        let r0 = self.s(&s2, &q.y);
        let r = self.a(&r0, &r0);
        let v = self.m(&q.x, &i);
        let x3 = self.s(&self.s(&self.m(&r, &r), &j), &self.a(&v, &v));
        let y1j = self.m(&q.y, &j);
        let y3 = self.s(&self.m(&r, &self.s(&v, &x3)), &self.a(&y1j, &y1j));
        let zh = self.a(&q.z, &h);
        let z3 = self.s(&self.s(&self.m(&zh, &zh), &z1z1), &hh);
        Jac {
            x: x3,
            y: y3,
            z: z3,
        }
    }

    /// `k * G`, affine.
    fn mul_base(&self, k: &U256) -> (U256, U256) {
        let mut acc: Option<Jac> = None;
        for bit in (0..256).rev() {
            if let Some(a) = acc {
                acc = Some(self.double(&a));
            }
            if (k[bit / 64] >> (bit % 64)) & 1 == 1 {
                acc = Some(match acc {
                    None => Jac {
                        x: self.gx,
                        y: self.gy,
                        z: [1, 0, 0, 0],
                    },
                    Some(a) => self.add_affine(&a, &self.gx, &self.gy),
                });
            }
        }
        let q = acc.expect("k is not zero");
        let zi = inv_mod(&q.z, &self.p);
        let zi2 = self.m(&zi, &zi);
        (self.m(&q.x, &zi2), self.m(&q.y, &self.m(&zi2, &zi)))
    }

    /// ECDSA over the SHA-256 digest `e`, with a deterministic `k` (a test
    /// key; real signers must not do this).
    fn sign(&self, d: &U256, e: &[u8; 32]) -> (U256, U256) {
        let e = reduce(&from_be(e), &self.n);
        let mut counter = 0u8;
        loop {
            let mut h = Sha256::new();
            h.update(b"k");
            h.update(to_be(d));
            h.update(to_be(&e));
            h.update([counter]);
            let k = reduce(&from_be(&h.finalize().into()), &self.n);
            counter += 1;
            if is_zero(&k) {
                continue;
            }
            let (x, _) = self.mul_base(&k);
            let r = reduce(&x, &self.n);
            if is_zero(&r) {
                continue;
            }
            let rd = mul_mod(&r, d, &self.n);
            let s = mul_mod(&inv_mod(&k, &self.n), &add_mod(&e, &rd, &self.n), &self.n);
            if !is_zero(&s) {
                return (r, s);
            }
        }
    }
}

fn ssh_string(out: &mut Vec<u8>, s: &[u8]) {
    out.extend_from_slice(&(s.len() as u32).to_be_bytes());
    out.extend_from_slice(s);
}

fn mpint(a: &U256) -> Vec<u8> {
    let be = to_be(a);
    let first = be.iter().position(|&b| b != 0).unwrap_or(32);
    let mut out = Vec::new();
    if first < 32 && be[first] & 0x80 != 0 {
        out.push(0);
    }
    out.extend_from_slice(&be[first..]);
    out
}

/// The throwaway software "security key".
pub(crate) struct TestSkKey {
    curve: Curve,
    d: U256,
    blob: Vec<u8>,
}

impl TestSkKey {
    /// TEST KEY, never trust.
    pub(crate) fn new() -> Self {
        let curve = p256();
        let d = reduce(&from_be(&Sha256::digest(TEST_KEY_SEED).into()), &curve.n);
        let (x, y) = curve.mul_base(&d);
        let mut q = vec![0x04];
        q.extend_from_slice(&to_be(&x));
        q.extend_from_slice(&to_be(&y));
        let mut blob = Vec::new();
        ssh_string(&mut blob, REQUIRED_KEY_TYPE.as_bytes());
        ssh_string(&mut blob, b"nistp256");
        ssh_string(&mut blob, &q);
        ssh_string(&mut blob, b"ssh:");
        Self { curve, d, blob }
    }

    /// The public key blob (SSH wire form).
    pub(crate) fn blob(&self) -> &[u8] {
        &self.blob
    }

    /// The key as an allowed-signers key field: type and base64.
    pub(crate) fn public_line(&self) -> String {
        let mut b64 = hex::base64_unpadded(&self.blob);
        while !b64.len().is_multiple_of(4) {
            b64.push('=');
        }
        format!("{REQUIRED_KEY_TYPE} {b64}")
    }

    /// An armoured `SSHSIG` over `message` in `namespace`, with the given
    /// security-key flags, exactly as a security key would return it.
    pub(crate) fn sign(&self, namespace: &str, message: &[u8], flags: u8) -> String {
        let mut signed = Vec::new();
        signed.extend_from_slice(b"SSHSIG");
        ssh_string(&mut signed, namespace.as_bytes());
        ssh_string(&mut signed, b"");
        ssh_string(&mut signed, b"sha512");
        ssh_string(&mut signed, &Sha512::digest(message));
        let counter = 7u32;
        let mut tbs = Vec::new();
        tbs.extend_from_slice(&Sha256::digest(b"ssh:"));
        tbs.push(flags);
        tbs.extend_from_slice(&counter.to_be_bytes());
        tbs.extend_from_slice(&Sha256::digest(&signed));
        let (r, s) = self.curve.sign(&self.d, &Sha256::digest(&tbs).into());
        let mut rs = Vec::new();
        ssh_string(&mut rs, &mpint(&r));
        ssh_string(&mut rs, &mpint(&s));
        let mut sig = Vec::new();
        ssh_string(&mut sig, REQUIRED_KEY_TYPE.as_bytes());
        ssh_string(&mut sig, &rs);
        sig.push(flags);
        sig.extend_from_slice(&counter.to_be_bytes());
        let mut blob = Vec::new();
        blob.extend_from_slice(b"SSHSIG");
        blob.extend_from_slice(&1u32.to_be_bytes());
        ssh_string(&mut blob, &self.blob);
        ssh_string(&mut blob, namespace.as_bytes());
        ssh_string(&mut blob, b"");
        ssh_string(&mut blob, b"sha512");
        ssh_string(&mut blob, &sig);
        synthetic::armour(&blob)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_curve_arithmetic_is_right() {
        let c = p256();
        // 1 * G is G, and n * G would be infinity: (n - 1) * G is -G.
        assert_eq!(c.mul_base(&[1, 0, 0, 0]), (c.gx, c.gy));
        let (x, y) = c.mul_base(&sub(&c.n, &[1, 0, 0, 0]).0);
        assert_eq!(x, c.gx);
        assert_eq!(y, sub(&c.p, &c.gy).0);
        // 2 * G, from SEC test vectors (NIST P-256, k = 2).
        let (x2, y2) = c.mul_base(&[2, 0, 0, 0]);
        assert_eq!(
            x2,
            from_hex("7cf27b188d034f7e8a52380304b51ac3c08969e277f21b35a60b48fc47669978")
        );
        assert_eq!(
            y2,
            from_hex("07775510db8ed040293d9ac69f7430dbba7dade63ce982299e04b79d227873d1")
        );
        // Inversion.
        let a = from_hex("00000000000000000000000000000000000000000000000000000000deadbeef");
        assert_eq!(mul_mod(&a, &inv_mod(&a, &c.p), &c.p), [1, 0, 0, 0]);
    }

    #[test]
    fn mpint_is_minimal() {
        assert_eq!(mpint(&[0, 0, 0, 0]), Vec::<u8>::new());
        assert_eq!(mpint(&[0x7f, 0, 0, 0]), vec![0x7f]);
        assert_eq!(mpint(&[0x80, 0, 0, 0]), vec![0, 0x80]);
    }
}
