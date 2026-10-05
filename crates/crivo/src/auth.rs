//! Dashboard authentication: one admin password stored as an Argon2 hash,
//! random session tokens, and a limit on failed logins.

use std::collections::HashMap;
use std::fmt::Write;
use std::net::IpAddr;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use anyhow::Context;
use argon2::Argon2;
use argon2::password_hash::phc::PasswordHash;
use argon2::password_hash::{PasswordHasher, PasswordVerifier};

/// How long a login lasts.
pub const SESSION_TTL: Duration = Duration::from_secs(7 * 24 * 3600);
/// Failed logins allowed from one address before it has to wait.
const MAX_FAILURES: u32 = 5;
/// How long an address is locked out after too many failures.
const LOCKOUT: Duration = Duration::from_secs(15 * 60);

/// Hashes a password with Argon2id and a random salt, in PHC string format
/// (`$argon2id$v=19$...`), which is what goes into the config file.
pub fn hash_password(password: &str) -> anyhow::Result<String> {
    let hash = Argon2::default()
        .hash_password(password.as_bytes())
        .map_err(|e| anyhow::anyhow!("hashing failed: {e}"))?;
    Ok(hash.to_string())
}

/// Checks that `hash` is a PHC string Argon2 can verify against.
pub fn check_hash(hash: &str) -> anyhow::Result<()> {
    PasswordHash::new(hash)
        .map(|_| ())
        .map_err(|e| anyhow::anyhow!("{e}"))
        .context(
            "password_hash is not a valid Argon2 hash; generate one with `crivo hash-password`",
        )
}

/// Constant-time comparison is done inside Argon2's verification.
pub fn verify_password(hash: &str, password: &str) -> bool {
    PasswordHash::new(hash).is_ok_and(|parsed| {
        Argon2::default()
            .verify_password(password.as_bytes(), &parsed)
            .is_ok()
    })
}

/// Logged-in sessions, by token. Kept in memory: restarting Crivo logs
/// everyone out, which is fine for a single-admin dashboard.
#[derive(Default)]
pub struct Sessions(Mutex<HashMap<String, Instant>>);

impl Sessions {
    /// Starts a session and returns its token: 32 random bytes as hex.
    pub fn create(&self, now: Instant) -> anyhow::Result<String> {
        let mut bytes = [0u8; 32];
        getrandom::fill(&mut bytes).map_err(|e| anyhow::anyhow!("no randomness available: {e}"))?;
        let token = bytes.iter().fold(String::with_capacity(64), |mut s, b| {
            let _ = write!(s, "{b:02x}");
            s
        });
        let mut map = self.lock();
        map.retain(|_, expires| *expires > now);
        map.insert(token.clone(), now + SESSION_TTL);
        Ok(token)
    }

    pub fn is_valid(&self, token: &str, now: Instant) -> bool {
        self.lock().get(token).is_some_and(|expires| *expires > now)
    }

    pub fn remove(&self, token: &str) {
        self.lock().remove(token);
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Instant>> {
        // Every update is a single insert or remove; a poisoned map is intact.
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Counts login attempts per address. An attempt counts as soon as it
/// starts, before the password is checked, so firing many requests at once
/// gets no more guesses than sending them one by one. A successful login
/// clears the count. After `MAX_FAILURES` attempts, that address is refused
/// until `LOCKOUT` has passed since its first attempt.
#[derive(Default)]
pub struct LoginLimiter(Mutex<HashMap<IpAddr, (u32, Instant)>>);

impl LoginLimiter {
    /// Records an attempt from `ip`, or returns `Err(wait)` if it is locked
    /// out (in which case nothing is recorded).
    pub fn attempt(&self, ip: IpAddr, now: Instant) -> Result<(), Duration> {
        let mut map = self.lock();
        let entry = map.entry(ip).or_insert((0, now));
        let elapsed = now.duration_since(entry.1);
        if elapsed >= LOCKOUT {
            *entry = (0, now);
        } else if entry.0 >= MAX_FAILURES {
            return Err(LOCKOUT - elapsed);
        }
        entry.0 += 1;
        Ok(())
    }

    pub fn succeeded(&self, ip: IpAddr) {
        self.lock().remove(&ip);
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<IpAddr, (u32, Instant)>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use super::*;

    #[test]
    fn hash_then_verify() {
        let hash = hash_password("correct horse").unwrap();
        assert!(hash.starts_with("$argon2id$"));
        assert!(check_hash(&hash).is_ok());
        assert!(verify_password(&hash, "correct horse"));
        assert!(!verify_password(&hash, "wrong"));
        // Same password, different salt.
        assert_ne!(hash, hash_password("correct horse").unwrap());
    }

    #[test]
    fn invalid_hashes_are_rejected() {
        assert!(check_hash("plaintext").is_err());
        assert!(!verify_password("plaintext", "plaintext"));
    }

    #[test]
    fn sessions_are_random_expire_and_can_be_removed() {
        let sessions = Sessions::default();
        let t0 = Instant::now();
        let a = sessions.create(t0).unwrap();
        let b = sessions.create(t0).unwrap();
        assert_eq!(a.len(), 64);
        assert_ne!(a, b);
        assert!(sessions.is_valid(&a, t0));
        assert!(!sessions.is_valid("forged", t0));
        assert!(!sessions.is_valid(&a, t0 + SESSION_TTL));
        sessions.remove(&b);
        assert!(!sessions.is_valid(&b, t0));
    }

    #[test]
    fn limiter_locks_out_after_repeated_attempts() {
        let limiter = LoginLimiter::default();
        let ip = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 9));
        let other = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 10));
        let t0 = Instant::now();
        for _ in 0..MAX_FAILURES {
            assert!(limiter.attempt(ip, t0).is_ok());
        }
        // The next attempt is refused before any password is checked, even
        // if the earlier ones are all still in flight.
        assert!(limiter.attempt(ip, t0).is_err());
        assert!(
            limiter.attempt(other, t0).is_ok(),
            "other addresses are unaffected"
        );
        assert!(limiter.attempt(ip, t0 + LOCKOUT).is_ok(), "lockout ends");
    }

    #[test]
    fn success_clears_attempts() {
        let limiter = LoginLimiter::default();
        let ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
        let t0 = Instant::now();
        for _ in 0..MAX_FAILURES - 1 {
            limiter.attempt(ip, t0).unwrap();
        }
        limiter.succeeded(ip);
        for _ in 0..MAX_FAILURES {
            assert!(limiter.attempt(ip, t0).is_ok());
        }
    }
}
