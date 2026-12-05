//! Signed run heads: truncation detection for journals.
//!
//! A hash chain shows that no entry was changed or removed from the middle
//! of a run, but not that the run's last entries weren't cut off. So each
//! journal store keeps every run's head: the sequence number and hash of its
//! last entry, written in the same transaction as the entries.
//!
//! On its own, a head stops accidental or naive truncation: someone who can
//! write the file could still update it. With a journal key
//! (`JACKLINE_JOURNAL_KEY`), each head is signed with a keyed BLAKE3 hash, so
//! truncating a run, or rewriting its entries and chain, needs the key too.
//! Deleting a whole run, head included, is still possible; anchoring heads
//! outside the journal is the answer to that, and isn't built yet.

/// The environment variable that holds the journal key (any string; at least
/// 32 characters of randomness is advised).
pub const KEY_ENV: &str = "JACKLINE_JOURNAL_KEY";

/// A key derived from the configured secret, if one is set.
pub fn key_from_env() -> Option<[u8; 32]> {
    let secret = std::env::var(KEY_ENV).ok().filter(|s| !s.is_empty())?;
    Some(derive_key(&secret))
}

pub fn derive_key(secret: &str) -> [u8; 32] {
    blake3::derive_key("jackline journal head signing v1", secret.as_bytes())
}

/// The signature of a run's head.
pub fn head_mac(key: &[u8; 32], run_id: &str, seq: u64, hash: &[u8]) -> [u8; 32] {
    let mut h = blake3::Hasher::new_keyed(key);
    h.update(&(run_id.len() as u64).to_le_bytes());
    h.update(run_id.as_bytes());
    h.update(&seq.to_le_bytes());
    h.update(&(hash.len() as u64).to_le_bytes());
    h.update(hash);
    *h.finalize().as_bytes()
}

/// A stored head: the last entry's position and hash, and its signature.
pub type Head<'a> = (u64, &'a [u8], Option<&'a [u8]>);

/// Compare a stored head with a run's last entry, and its signature with the
/// key. `None` when they agree; otherwise why not.
pub fn check_head(
    key: Option<&[u8; 32]>,
    run_id: &str,
    head: Option<Head<'_>>,
    last: Option<(u64, &[u8])>,
) -> Option<String> {
    let Some((head_seq, head_hash, mac)) = head else {
        return key.map(|_| {
            format!("run {run_id} has no recorded head, so removed entries can't be ruled out (it was written without a journal key, or its head was deleted)")
        });
    };
    match last {
        Some((seq, hash)) if seq == head_seq && hash == head_hash => {}
        Some((seq, _)) if seq < head_seq => {
            return Some(format!(
                "run {run_id} ends at entry {seq}, but its recorded head is entry {head_seq}: entries were removed"
            ))
        }
        Some(_) => {
            return Some(format!(
                "run {run_id}'s last entry doesn't match its recorded head: the journal was edited"
            ))
        }
        None => return Some(format!("run {run_id} has a recorded head but no entries")),
    }
    if let Some(key) = key {
        match mac {
            Some(m) if m == head_mac(key, run_id, head_seq, head_hash) => {}
            Some(_) => {
                return Some(format!(
                    "run {run_id}'s head signature doesn't match this journal key: the journal was edited, or the key changed"
                ))
            }
            None => {
                return Some(format!(
                    "run {run_id}'s head isn't signed; it was written without a journal key"
                ))
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heads_catch_truncation_and_forged_signatures() {
        let key = derive_key("secret");
        let h = [7u8; 32];
        let mac = head_mac(&key, "r", 5, &h);
        let head = Some((5, &h[..], Some(&mac[..])));
        assert_eq!(check_head(Some(&key), "r", head, Some((5, &h))), None);
        assert!(check_head(Some(&key), "r", head, Some((3, &[1; 32])))
            .unwrap()
            .contains("entries were removed"));
        let other = derive_key("other");
        assert!(check_head(Some(&other), "r", head, Some((5, &h)))
            .unwrap()
            .contains("signature"));
        // Without a key, an unsigned head still catches truncation.
        assert!(check_head(None, "r", Some((5, &h, None)), Some((4, &h))).is_some());
        assert_eq!(check_head(None, "r", None, Some((4, &h))), None);
        assert!(check_head(Some(&key), "r", None, Some((4, &h))).is_some());
    }
}
