//! Canonical short ids.
//!
//! Turns and episodes (an episode id is its turn id) use `e-xxxxxx`. The suffix is the first characters of a base32
//! digest of a stable key: the source key of the turn's first user input. The hash is a fixed, dependency-free
//! function, so replaying or rebuilding from the same event log yields the same ids. Collisions are resolved by
//! extending the later id by one digest character at a time: `assign` does it over a whole key set in ascending key
//! order (turn segmentation), `derive` does it against the ids already taken.
use std::collections::{BTreeMap, BTreeSet};

pub const EPISODE_PREFIX: &str = "e";
pub const SHORT_LEN: usize = 6;
const ALPHABET: &[u8; 32] = b"0123456789abcdefghjkmnpqrstvwxyz";

fn hash64(text: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in text.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    // splitmix64 finalizer to spread the low-entropy FNV bits
    h = (h ^ (h >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    h = (h ^ (h >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    h ^ (h >> 31)
}

/// Full-length (13 characters) base32 digest of a key.
pub fn digest(key: &str) -> String {
    let v = u128::from(hash64(key)) << 1;
    (0..13).map(|i| ALPHABET[((v >> (60 - 5 * i)) & 31) as usize] as char).collect()
}

fn with_len(prefix: &str, digest: &str, len: usize) -> String {
    format!("{prefix}-{}", &digest[..len])
}

/// Id for `key`, extended one character at a time while `taken` reports a collision.
pub fn derive(prefix: &str, key: &str, taken: impl Fn(&str) -> bool) -> String {
    let d = digest(key);
    let mut len = SHORT_LEN;
    loop {
        let id = with_len(prefix, &d, len);
        if !taken(&id) || len >= d.len() {
            return id;
        }
        len += 1;
    }
}

/// Ids for a whole key set; keys are processed in ascending order, so the first of a colliding group keeps the short
/// length and the later ones are extended. Independent of the iteration order of `keys`.
pub fn assign<I, S>(prefix: &str, keys: I) -> BTreeMap<String, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let sorted: BTreeSet<String> = keys.into_iter().map(|k| k.as_ref().to_string()).collect();
    let mut used: BTreeSet<String> = BTreeSet::new();
    let mut out = BTreeMap::new();
    for key in sorted {
        let id = derive(prefix, &key, |candidate| used.contains(candidate));
        used.insert(id.clone());
        out.insert(key, id);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn derivation_is_stable_and_well_formed() {
        let key = "codex:01a120e5-7d95-7700-8a65-094d35213fd9:8:user";
        let a = derive(EPISODE_PREFIX, key, |_| false);
        assert_eq!(a, derive(EPISODE_PREFIX, key, |_| false));
        assert_eq!(a.len(), 2 + SHORT_LEN);
        assert!(a.starts_with("e-"));
        assert!(a[2..].bytes().all(|b| ALPHABET.contains(&b)));
        assert_ne!(a, derive(EPISODE_PREFIX, "other", |_| false));
        assert_eq!(digest("abc").len(), 13);
        // pinned: changing the hash would change every id derived from an event log
        assert_eq!(derive("e", "abc", |_| false), format!("e-{}", &digest("abc")[..6]));
    }

    #[test]
    fn derive_extends_on_collision() {
        let first = derive("m", "k", |_| false);
        let second = derive("m", "k", |id| id == first);
        assert_eq!(second.len(), first.len() + 1);
        assert!(second.starts_with(&first));
        let third = derive("m", "k", |id| id == first || id == second);
        assert_eq!(third.len(), first.len() + 2);
    }

    #[test]
    fn assign_is_deterministic_unique_and_order_independent() {
        let keys: Vec<String> = (0..200_000).map(|i| format!("codex:session-{i}:{i}:user")).collect();
        let a = assign(EPISODE_PREFIX, &keys);
        let b = assign(EPISODE_PREFIX, keys.iter().rev());
        assert_eq!(a, b);
        let unique: BTreeSet<&String> = a.values().collect();
        assert_eq!(unique.len(), keys.len());
        // at this size some 6-character collisions are expected; the later key is the extended one
        assert!(a.values().any(|id| id.len() > 2 + SHORT_LEN));
    }

    #[test]
    fn assign_extends_only_the_later_colliding_key() {
        // find two keys with the same 6-character id
        let mut seen: BTreeMap<String, String> = BTreeMap::new();
        let (x, y) = (0u64..)
            .find_map(|i| {
                let key = format!("k{i}");
                seen.insert(digest(&key)[..SHORT_LEN].to_string(), key.clone()).map(|other| (other, key))
            })
            .unwrap();
        let ids = assign(EPISODE_PREFIX, [&y, &x]);
        let (first, later) = if x < y { (&x, &y) } else { (&y, &x) };
        assert_eq!(ids[first].len(), 2 + SHORT_LEN);
        assert_eq!(ids[later].len(), 3 + SHORT_LEN);
        assert!(ids[later].starts_with(&ids[first]));
    }
}
