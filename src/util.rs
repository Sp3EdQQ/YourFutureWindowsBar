//! Small helpers that keep the JavaScript semantics the original relies on (Math.round,
//! toFixed, parseFloat) and the listener sets every service uses (`Set<() => void>` + unsubscribe).

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::thread::LocalKey;

/// The function `onX(fn)` returns: call it to unsubscribe.
pub type Unsub = Box<dyn FnOnce()>;

/// `Math.round`: halves go up (towards +∞), unlike `f64::round`, which goes away from zero.
/// The Polish plural form for `n`: 1 okno, 2-4 okna (not 12-14), 5+ okien.
pub fn plural_pl<'a>(n: usize, one: &'a str, few: &'a str, many: &'a str) -> &'a str {
    if n == 1 {
        one
    } else if (2..=4).contains(&(n % 10)) && !(12..=14).contains(&(n % 100)) {
        few
    } else {
        many
    }
}

/// "3 otwarte okna", "5 otwartych okien".
pub fn open_windows_pl(n: usize) -> String {
    format!(
        "{n} {}",
        plural_pl(n, "otwarte okno", "otwarte okna", "otwartych okien")
    )
}

pub fn js_round(x: f64) -> f64 {
    (x + 0.5).floor()
}

/// `Number.prototype.toFixed`: halves of the decimal go up, as in JavaScript.
pub fn js_to_fixed(x: f64, digits: usize) -> String {
    let k = 10f64.powi(digits as i32);
    format!("{:.*}", digits, js_round(x * k) / k)
}

/// `parseFloat`: the longest numeric prefix after leading white space ("12px" → 12), NaN without one.
pub fn js_parse_float(s: &str) -> f64 {
    let s = s.trim_start();
    let bytes = s.as_bytes();
    let mut end = 0;
    let mut i = 0;
    if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
        i += 1;
    }
    let mut digits = false;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
        digits = true;
        end = i;
    }
    if i < bytes.len() && bytes[i] == b'.' {
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
            digits = true;
            end = i;
        }
    }
    if digits && i < bytes.len() && (bytes[i] == b'e' || bytes[i] == b'E') {
        let mut j = i + 1;
        if j < bytes.len() && (bytes[j] == b'+' || bytes[j] == b'-') {
            j += 1;
        }
        let start = j;
        while j < bytes.len() && bytes[j].is_ascii_digit() {
            j += 1;
        }
        if j > start {
            end = j;
        }
    }
    if !digits {
        return f64::NAN;
    }
    s[..end].parse().unwrap_or(f64::NAN)
}

/// A set of listeners, as the original's `Set<(e) => void>`: added, removed and called in order.
/// Emitting works on a snapshot, so a listener may subscribe or unsubscribe while it runs.
pub struct Listeners<E: ?Sized> {
    next: Cell<u64>,
    list: RefCell<Vec<(u64, Listener<E>)>>,
}

type Listener<E> = Rc<dyn Fn(&E)>;

impl<E: ?Sized> Default for Listeners<E> {
    fn default() -> Self {
        Self {
            next: Cell::new(1),
            list: RefCell::new(Vec::new()),
        }
    }
}

impl<E: ?Sized + 'static> Listeners<E> {
    pub fn add(&self, f: impl Fn(&E) + 'static) -> u64 {
        let id = self.next.get();
        self.next.set(id + 1);
        self.list.borrow_mut().push((id, Rc::new(f)));
        id
    }

    pub fn remove(&self, id: u64) {
        self.list.borrow_mut().retain(|(i, _)| *i != id);
    }

    pub fn len(&self) -> usize {
        self.list.borrow().len()
    }

    /// Calls every listener; a panicking one is logged and the rest still run.
    pub fn emit(&self, event: &E) {
        let snapshot: Vec<_> = self.list.borrow().iter().map(|(_, f)| f.clone()).collect();
        for f in snapshot {
            crate::rt::guard("listener", || f(event));
        }
    }
}

/// Subscribes to a thread-local listener set and returns the unsubscribe function.
pub fn subscribe<E: ?Sized + 'static>(key: &'static LocalKey<Listeners<E>>, f: impl Fn(&E) + 'static) -> Unsub {
    let id = key.with(|l| l.add(f));
    Box::new(move || key.with(|l| l.remove(id)))
}

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Standard base64 with padding (the backup file's theme images).
pub fn base64_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(B64[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// The reverse of `base64_encode`; None for anything that is not base64 (whitespace is skipped).
pub fn base64_decode(text: &str) -> Option<Vec<u8>> {
    let digits: Vec<u8> = text
        .bytes()
        .filter(|b| !b.is_ascii_whitespace())
        .take_while(|&b| b != b'=')
        .map(|b| B64.iter().position(|&d| d == b).map(|i| i as u8))
        .collect::<Option<_>>()?;
    if digits.len() % 4 == 1 {
        return None;
    }
    let mut out = Vec::with_capacity(digits.len() * 3 / 4);
    for chunk in digits.chunks(4) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, &d)| n | (u32::from(d) << (18 - 6 * i)));
        out.push((n >> 16) as u8);
        if chunk.len() > 2 {
            out.push((n >> 8) as u8);
        }
        if chunk.len() > 3 {
            out.push(n as u8);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rounding_matches_javascript() {
        assert_eq!(js_round(2.5), 3.0);
        assert_eq!(js_round(-2.5), -2.0);
        assert_eq!(js_round(23.0), 23.0);
        assert_eq!(js_to_fixed(0.625, 2), "0.63");
        assert_eq!(js_to_fixed(1.0, 2), "1.00");
    }

    #[test]
    fn parse_float_takes_the_numeric_prefix() {
        assert_eq!(js_parse_float(" 0.05"), 0.05);
        assert_eq!(js_parse_float("12px"), 12.0);
        assert_eq!(js_parse_float("1e3x"), 1000.0);
        assert!(js_parse_float("abc").is_nan());
    }

    #[test]
    fn polish_plurals() {
        assert_eq!(open_windows_pl(1), "1 otwarte okno");
        assert_eq!(open_windows_pl(3), "3 otwarte okna");
        assert_eq!(open_windows_pl(5), "5 otwartych okien");
        assert_eq!(open_windows_pl(12), "12 otwartych okien");
        assert_eq!(open_windows_pl(22), "22 otwarte okna");
    }

    #[test]
    fn base64_round_trip() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
        let data: Vec<u8> = (0..=255).collect();
        assert_eq!(base64_decode(&base64_encode(&data)), Some(data));
        assert_eq!(
            base64_decode(
                "Zm9v
YmE="
            ),
            Some(b"fooba".to_vec())
        );
        assert_eq!(base64_decode("Zm9v!"), None);
    }
}
