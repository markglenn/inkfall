//! Who may use the server: a browser that was given the code the reader
//! shows. It then keeps a key in a cookie, so it's asked only once.

use alloc::{format, string::String};

/// Wrong codes in a row before nobody may try for [`WAIT_MS`]: guessing a
/// million codes five every half minute takes months.
const TRIES: u8 = 5;
const WAIT_MS: u64 = 30_000;

const COOKIE: &str = "inkfall";

pub struct Access {
    code: String,
    key: String,
    wrong: u8,
    /// Nobody may try before this time.
    wait_until: u64,
    now: u64,
}

pub enum Refused {
    Wrong,
    /// Too many wrong ones: not even looked at.
    Wait,
}

impl Access {
    /// A new code from `random`, and the `key` browsers are given for it
    /// (kept on the card: `App::web_key`).
    pub fn new(random: [u8; 4], key: String) -> Self {
        Self { code: format!("{:06}", u32::from_le_bytes(random) % 1_000_000), key, wrong: 0, wait_until: 0, now: 0 }
    }

    /// The code to show on the reader: six digits.
    pub fn code(&self) -> &str {
        &self.code
    }

    /// The clock, in milliseconds. Set it before each round of serving.
    pub fn set_time(&mut self, ms: u64) {
        self.now = ms;
    }

    pub(crate) fn sign_in(&mut self, code: &str) -> Result<(), Refused> {
        if self.now < self.wait_until {
            return Err(Refused::Wait);
        }
        if same(code.trim(), &self.code) {
            self.wrong = 0;
            return Ok(());
        }
        self.wrong += 1;
        if self.wrong == TRIES {
            self.wrong = 0;
            self.wait_until = self.now + WAIT_MS;
        }
        Err(Refused::Wrong)
    }

    /// The `Set-Cookie` for a browser that gave the code: for a year, and
    /// neither scripts nor other sites' requests get it.
    pub(crate) fn cookie(&self) -> String {
        format!("{COOKIE}={}; Path=/; Max-Age=31536000; HttpOnly; SameSite=Strict", self.key)
    }

    /// Does this `Cookie` header hold the key?
    pub(crate) fn knows(&self, cookies: &str) -> bool {
        cookies.split(';').filter_map(|c| c.trim().split_once('=')).any(|(name, v)| name == COOKIE && same(v, &self.key))
    }
}

/// Equal? Taking as long wherever they differ, which says nothing of how
/// much of a guess was right.
fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && !b.is_empty() && a.bytes().zip(b.bytes()).fold(0, |d, (a, b)| d | (a ^ b)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guessing_has_to_wait() {
        let mut a = Access::new([1, 0, 0, 0], "key".into());
        assert_eq!(a.code(), "000001");
        a.set_time(1000);
        for _ in 0..TRIES {
            assert!(matches!(a.sign_in("999999"), Err(Refused::Wrong)));
        }
        assert!(matches!(a.sign_in("000001"), Err(Refused::Wait)), "even the right one");
        a.set_time(1000 + WAIT_MS);
        assert!(a.sign_in(" 000001 ").is_ok());
    }

    #[test]
    fn cookies() {
        let a = Access::new([0; 4], "key".into());
        assert!(a.knows("inkfall=key") && a.knows("x=1; inkfall=old; inkfall=key"));
        assert!(!a.knows("") && !a.knows("inkfall=") && !a.knows("inkfall=ke") && !a.knows("other=key"));
        assert!(!Access::new([0; 4], String::new()).knows("inkfall="), "no key: nobody");
    }
}
