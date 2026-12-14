//! Account cookies, the WebDAV password and TV source addresses are kept
//! encrypted in data.json
//! with Windows' per-user protection (DPAPI): another Windows account, or
//! the file copied to another computer, can't read them. Elsewhere the app
//! hands in its own protection with set_backend (Android: a key kept in the
//! phone's Keystore); without one nothing secret is saved.
//!
//! On disk a protected value is "dpapi:" plus hex. Plain values from files
//! saved before this are still read, and are protected on the next save.

#[cfg(windows)]
const PREFIX: &str = "dpapi:";
#[cfg(not(windows))]
const PREFIX: &str = "ks:";

#[cfg(windows)]
#[repr(C)]
struct Blob {
    len: u32,
    data: *mut u8,
}

#[cfg(windows)]
#[link(name = "crypt32")]
extern "system" {
    fn CryptProtectData(input: *const Blob, desc: *const u16, entropy: *const Blob, reserved: *mut u8, prompt: *mut u8, flags: u32, out: *mut Blob) -> i32;
    fn CryptUnprotectData(input: *const Blob, desc: *mut *mut u16, entropy: *const Blob, reserved: *mut u8, prompt: *mut u8, flags: u32, out: *mut Blob) -> i32;
}
#[cfg(windows)]
#[link(name = "kernel32")]
extern "system" {
    fn LocalFree(p: *mut u8) -> *mut u8;
}

#[cfg(windows)]
/// CRYPTPROTECT_UI_FORBIDDEN
const NO_UI: u32 = 0x1;

#[cfg(windows)]
fn run(input: &[u8], protect: bool) -> Option<Vec<u8>> {
    let blob = Blob { len: input.len() as u32, data: input.as_ptr().cast_mut() };
    let mut out = Blob { len: 0, data: std::ptr::null_mut() };
    let ok = unsafe {
        if protect {
            CryptProtectData(&blob, std::ptr::null(), std::ptr::null(), std::ptr::null_mut(), std::ptr::null_mut(), NO_UI, &mut out)
        } else {
            CryptUnprotectData(&blob, std::ptr::null_mut(), std::ptr::null(), std::ptr::null_mut(), std::ptr::null_mut(), NO_UI, &mut out)
        }
    };
    if ok == 0 || out.data.is_null() {
        return None;
    }
    let bytes = unsafe { std::slice::from_raw_parts(out.data, out.len as usize) }.to_vec();
    unsafe { LocalFree(out.data) };
    Some(bytes)
}

/// Encrypts (true) or decrypts (false) bytes; None when it can't.
pub type Backend = fn(&[u8], bool) -> Option<Vec<u8>>;

#[cfg(not(windows))]
static BACKEND: std::sync::OnceLock<Backend> = std::sync::OnceLock::new();

/// The platform's protection, set once at startup. Until then (or without
/// one) nothing can be encrypted, so secrets are not saved at all.
#[cfg(not(windows))]
pub fn set_backend(f: Backend) {
    let _ = BACKEND.set(f);
}

#[cfg(not(windows))]
fn run(input: &[u8], protect: bool) -> Option<Vec<u8>> {
    BACKEND.get().and_then(|f| f(input, protect))
}

/// The on-disk form of a secret, or None if Windows could not encrypt it.
/// There is no plain-text fallback: a secret is never written unencrypted.
pub fn protect(plain: &str) -> Option<String> {
    if plain.is_empty() {
        return Some(String::new());
    }
    run(plain.as_bytes(), true).map(|b| format!("{PREFIX}{}", b.iter().map(|x| format!("{x:02x}")).collect::<String>()))
}

/// The secret from its on-disk form. A value this Windows account can't
/// decrypt (another account or computer) comes back empty: log in again.
pub fn unprotect(stored: &str) -> String {
    let Some(hex) = stored.strip_prefix(PREFIX) else { return stored.to_string() };
    let bytes: Option<Vec<u8>> =
        (0..hex.len() / 2).map(|i| hex.get(i * 2..i * 2 + 2).and_then(|h| u8::from_str_radix(h, 16).ok())).collect();
    bytes.and_then(|b| run(&b, false)).and_then(|p| String::from_utf8(p).ok()).unwrap_or_default()
}

/// `#[serde(with = "crate::secret::field")]` for a String setting.
pub mod field {
    use serde::{ser::Error, Deserialize, Deserializer, Serializer};

    /// Failing here fails the whole save, so the file on disk (with the
    /// secret still encrypted) is left as it was.
    pub fn serialize<S: Serializer>(v: &str, s: S) -> Result<S::Ok, S::Error> {
        match super::protect(v) {
            Some(p) => s.serialize_str(&p),
            None => Err(S::Error::custom("加密失败，未保存登录信息")),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<String, D::Error> {
        Ok(super::unprotect(&String::deserialize(d)?))
    }
}

/// `#[serde(with = "crate::secret::address")]` for a room id: an id that is
/// an address (a TV channel's stream URL) is encrypted like a secret; the
/// platforms' plain room numbers are kept as they are.
pub mod address {
    use serde::{Deserializer, Serializer};

    pub fn serialize<S: Serializer>(v: &str, s: S) -> Result<S::Ok, S::Error> {
        if v.contains("://") {
            super::field::serialize(v, s)
        } else {
            s.serialize_str(v)
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<String, D::Error> {
        super::field::deserialize(d)
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn round_trips_and_reads_old_plain_values() {
        let p = protect("SESSDATA=abc; x=1").unwrap();
        assert!(p.starts_with(PREFIX) && !p.contains("SESSDATA"));
        assert_eq!(unprotect(&p), "SESSDATA=abc; x=1");
        assert_eq!(unprotect("plain-old"), "plain-old");
        assert_eq!(protect("").as_deref(), Some(""));
        assert_eq!(unprotect("dpapi:zz"), "");
    }

    #[test]
    fn only_addresses_are_encrypted() {
        #[derive(serde::Serialize, serde::Deserialize)]
        struct R(#[serde(with = "address")] String);
        let url = serde_json::to_string(&R("http://tv.example/a?key=K".into())).unwrap();
        assert!(url.contains(PREFIX) && !url.contains("key=K"));
        assert_eq!(serde_json::from_str::<R>(&url).unwrap().0, "http://tv.example/a?key=K");
        assert_eq!(serde_json::to_string(&R("12345".into())).unwrap(), "\"12345\"");
    }
}
