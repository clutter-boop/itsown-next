//! The small, versioned cache of exact pipeline first uses. A complete
//! menu and entry sample can replace a prior whole sample; corruption or
//! truncation must never turn an old full warmup into an empty hot gate.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const HEADER: &str = "VICPSOUSE1";
pub const BEFORE_LIMIT: usize = 512;
pub const AFTER_LIMIT: usize = 2048;

/// On a capped launch, spend some of the otherwise idle time before the
/// render-phase gate finishing the same hot set. Leave worker capacity for
/// real requests and bound the work even if the title stays at its menu.
pub struct HotTail {
    deadline: Instant,
    workers: u64,
}

impl HotTail {
    pub fn new(began: Instant, workers: u64) -> Self {
        Self {
            deadline: began + Duration::from_secs(30),
            workers: workers.saturating_sub(1).min(4),
        }
    }

    pub fn expired(&self, now: Instant) -> bool {
        now >= self.deadline
    }

    pub fn can_claim(&self, now: Instant, speculative_busy: u64) -> bool {
        !self.expired(now) && speculative_busy < self.workers
    }
}

/// Keep PIX and counted-ray runs from overwriting another variant's
/// warmup data, even though their identities would reject it on load.
pub fn variant_path(dir: &Path, stem: &str, capturing: bool, counted_sites: bool) -> PathBuf {
    let capture = if capturing { "-pix" } else { "" };
    let diagnostics = if counted_sites { "-diagnostics" } else { "" };
    dir.join(format!("{stem}{capture}{diagnostics}.txt"))
}

/// Bound the number of extra live graphics PSOs, independently of the
/// creation history. Only exact keys with measured in-play waits qualify;
/// retain the worst waits rather than letting a busy route replace them
/// with a long tail of smaller hitches.
#[derive(Clone, Default)]
pub struct Slow(HashMap<String, u64>);

impl Slow {
    pub const LIMIT: usize = 128;
    /// A 32-digit key, one space, up to 20 decimal digits, and a newline.
    pub const MAX_BYTES: usize = Self::LIMIT * 54;

    pub fn record(&mut self, key: &str, us: u64) -> bool {
        if let Some(previous) = self.0.get_mut(key) {
            if us <= *previous {
                return false;
            }
            *previous = us;
        } else {
            if self.0.len() >= Self::LIMIT {
                let (least, cost) = self.0.iter().min_by_key(|(key, cost)| (**cost, *key)).unwrap();
                if us <= *cost {
                    return false;
                }
                let least = least.clone();
                self.0.remove(&least);
            }
            self.0.insert(key.to_owned(), us);
        }
        true
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn keys(&self) -> impl Iterator<Item = &str> {
        self.0.keys().map(String::as_str)
    }

    pub fn cost(&self, key: &str) -> Option<u64> {
        self.0.get(key).copied()
    }

    pub fn decode_for_cache(text: &str, cache: &str) -> Option<Self> {
        let (stored, entries) = text.split_once('\n')?;
        (stored == cache && entries.len() <= Self::MAX_BYTES).then(|| Self::decode(entries))
    }

    pub fn encode_for_cache(&self, cache: &str) -> String {
        format!("{cache}\n{}", self.encode())
    }

    pub fn decode(text: &str) -> Self {
        let mut slow = Self::default();
        for (key, us) in text.lines().take(Self::LIMIT).filter_map(|line| line.split_once(' ')) {
            if key.len() == 32 && key.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
                && let Ok(us) = us.parse()
            {
                slow.record(key, us);
            }
        }
        slow
    }

    pub fn encode(&self) -> String {
        let mut text = String::new();
        for (key, us) in &self.0 {
            let _ = writeln!(text, "{key} {us}");
        }
        text
    }
}

/// The draw-rate meter sees world-like work only after a present, when
/// the next origin may already have handed out a frame token. Keep two
/// adjacent frames of candidates until the marker settles which to learn.
#[derive(Default)]
pub struct SlowEntry {
    pending: BTreeMap<u64, Slow>,
    world_from: Option<u64>,
}

impl SlowEntry {
    pub fn note(&mut self, history: &mut Slow, frame: u64, key: &str, us: u64) -> bool {
        if let Some(first) = self.world_from {
            return frame >= first && history.record(key, us);
        }
        let latest = self.pending.last_key_value().map_or(frame, |(&last, _)| last.max(frame));
        let first = latest.saturating_sub(1);
        self.pending.retain(|&candidate, _| candidate >= first);
        if frame >= first {
            self.pending.entry(frame).or_default().record(key, us);
        }
        false
    }

    pub fn world_started(&mut self, history: &mut Slow, frame: u64) -> bool {
        let first = frame.saturating_sub(1);
        self.world_from = Some(first);
        let mut changed = false;
        for (candidate, slow) in std::mem::take(&mut self.pending) {
            if candidate >= first {
                for (key, us) in slow.0 {
                    changed |= history.record(&key, us);
                }
            }
        }
        changed
    }
}

/// The variant uses the base creation record, not a separate record;
/// distinguish the two variants even when the base key is the same.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Key {
    pub base: String,
    pub quad: bool,
}

/// Use the existing budget, not a second batch: replay the learned
/// graphics keys by descending wait, then fill from the trace in first-use
/// order. A learned quad is not a duplicate of its unmasked base.
pub fn prioritize_hot(profile: &[Key], mut slow: Vec<(Key, u64)>) -> (Vec<Key>, usize) {
    slow.sort_unstable_by(|(a, x), (b, y)| y.cmp(x).then_with(|| (&a.base, a.quad).cmp(&(&b.base, b.quad))));
    let mut seen = HashSet::new();
    let limit = BEFORE_LIMIT + AFTER_LIMIT;
    let mut keys: Vec<_> = slow.iter().map(|(key, _)| key).filter(|key| seen.insert(*key))
        .take(limit).cloned().collect();
    let slow_count = keys.len();
    let remaining = limit - slow_count;
    keys.extend(profile.iter().filter(|key| seen.insert(*key)).take(remaining).cloned());
    (keys, slow_count)
}

/// Track the last required shader for each entry, by rank. The container
/// store streams each hash once; unrelated and incomplete entries must
/// not hold up a pipeline whose inputs are already available.
#[derive(Default)]
pub struct HotInputs<'a> {
    by_shader: HashMap<&'a str, Vec<usize>>,
    missing: Vec<usize>,
}

impl<'a> HotInputs<'a> {
    pub fn push(&mut self, hashes: impl IntoIterator<Item = &'a str>) {
        let rank = self.missing.len();
        let mut count = 0;
        for hash in hashes {
            self.by_shader.entry(hash).or_default().push(rank);
            count += 1;
        }
        self.missing.push(count);
    }

    pub fn wanted(&self) -> HashSet<&'a str> {
        self.by_shader.keys().copied().collect()
    }

    pub fn found(&mut self, hash: &str) -> impl Iterator<Item = usize> + '_ {
        self.by_shader.remove(hash).into_iter().flatten().filter(|&rank| {
            self.missing[rank] -= 1;
            self.missing[rank] == 0
        })
    }
}

#[derive(Default)]
pub struct Profile {
    pub before: Vec<Key>,
    pub after: Vec<Key>,
}

impl Profile {
    /// A trace is only replayable for the cache filled by the full gate.
    /// Old unscoped traces cannot attest that a full warmup used these
    /// translations or this host's PSO blobs.
    pub fn decode_for_cache(text: &str, cache: &str) -> Option<Vec<Key>> {
        let (stored, profile) = text.split_once('\n')?;
        (stored == cache).then(|| Self::decode(profile)).flatten()
    }

    pub fn encode_for_cache(&self, cache: &str) -> String {
        format!("{cache}\n{}", self.encode())
    }

    /// Returns the keys in first-use order, with menu uses first. Reject
    /// incomplete samples and duplicates instead of silently warming less.
    pub fn decode(text: &str) -> Option<Vec<Key>> {
        let mut lines = text.lines();
        if lines.next()? != HEADER {
            return None;
        }
        let before = lines.next()?.parse::<usize>().ok()?;
        let after = lines.next()?.parse::<usize>().ok()?;
        if before == 0 || before > BEFORE_LIMIT || after == 0 || after > AFTER_LIMIT {
            return None;
        }
        let mut keys = Vec::with_capacity(before + after);
        for _ in 0..before + after {
            let (kind, base) = lines.next()?.split_once(' ')?;
            if base.len() != 32 || !base.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()) {
                return None;
            }
            let quad = match kind {
                "base" => false,
                "quad" => true,
                _ => return None,
            };
            keys.push(Key { base: base.to_owned(), quad });
        }
        if lines.next().is_some() || keys.iter().collect::<HashSet<_>>().len() != keys.len() {
            return None;
        }
        Some(keys)
    }

    pub fn encode(&self) -> String {
        let mut text = format!("{HEADER}\n{}\n{}\n", self.before.len(), self.after.len());
        for key in self.before.iter().chain(&self.after) {
            let kind = if key.quad { "quad" } else { "base" };
            let _ = writeln!(text, "{kind} {}", key.base);
        }
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hot_tail_reserves_workers_and_expires_at_its_deadline() {
        let began = Instant::now();
        let tail = HotTail::new(began, 12);
        assert!(!tail.can_claim(began, 12));
        assert!(!tail.can_claim(began, 4));
        assert!(tail.can_claim(began, 3));
        assert!(tail.can_claim(began + Duration::from_secs(29), 0));
        assert!(!tail.can_claim(began + Duration::from_secs(30), 0));
        assert!(!HotTail::new(began, 2).can_claim(began, 1));
    }

    #[test]
    fn slow_history_paths_and_temporary_files_are_separate_per_variant() {
        let dir = Path::new("pipelines");
        let paths = [(false, false), (true, false), (false, true), (true, true)]
            .map(|(pix, counted)| variant_path(dir, "slow-graphics", pix, counted));
        assert_eq!(paths, [
            "slow-graphics.txt", "slow-graphics-pix.txt",
            "slow-graphics-diagnostics.txt", "slow-graphics-pix-diagnostics.txt",
        ].map(|name| dir.join(name)));
        assert_eq!(paths.map(|path| path.with_extension("tmp")).into_iter().collect::<HashSet<_>>().len(), 4);
    }

    #[test]
    fn slow_history_keeps_the_worst_exact_keys_within_its_budget() {
        let key = |i: usize| format!("{i:032x}");
        let mut slow = Slow::default();
        for i in 0..Slow::LIMIT {
            assert!(slow.record(&key(i), i as u64 + 1));
        }
        assert!(!slow.record(&key(Slow::LIMIT), 1));
        assert!(slow.record(&key(Slow::LIMIT), 1000));
        assert!(slow.record(&key(1), 2000));
        assert!(!slow.record(&key(1), 1999));
        let text = slow.encode();
        assert!(text.len() <= Slow::MAX_BYTES);
        let decoded = Slow::decode(&text);
        assert_eq!(decoded.0, slow.0);
        assert_eq!(decoded.keys().count(), Slow::LIMIT);
        assert!(!decoded.0.contains_key(&key(0)));
    }

    #[test]
    fn slow_entry_keeps_the_marker_frame_and_preceding_frame_but_not_earlier_loading() {
        let mut history = Slow::default();
        let mut entry = SlowEntry::default();
        assert!(!entry.note(&mut history, 37, "loading", 900_000));
        assert!(!entry.note(&mut history, 40, "entry", 30_000));
        assert!(!entry.note(&mut history, 39, "previous", 20_000));
        assert!(!entry.note(&mut history, 38, "late loading", 800_000));
        assert!(history.is_empty());

        assert!(entry.world_started(&mut history, 40));
        assert_eq!(history.len(), 2);
        assert_eq!(history.cost("entry"), Some(30_000));
        assert_eq!(history.cost("previous"), Some(20_000));
        assert!(!entry.note(&mut history, 38, "late loading", 800_000));
        assert!(entry.note(&mut history, 39, "late previous", 21_000));
        assert!(entry.note(&mut history, 41, "play", 22_000));
    }

    #[test]
    fn slow_history_discards_stale_timings_so_current_waits_can_replace_them() {
        let mut slow = Slow::default();
        for i in 0..Slow::LIMIT {
            assert!(slow.record(&format!("{i:032x}"), 100_000));
        }
        let text = slow.encode_for_cache("old-driver");
        let current = format!("{:032x}", Slow::LIMIT);
        let mut matched = Slow::decode_for_cache(&text, "old-driver").unwrap();
        assert_eq!(matched.len(), Slow::LIMIT);
        assert!(!matched.record(&current, 16_000));
        assert!(Slow::decode_for_cache(&slow.encode(), "new-driver").is_none());
        assert!(Slow::decode_for_cache(&text, "new-driver").is_none());
        let mut fresh = Slow::decode_for_cache(&text, "new-driver").unwrap_or_default();
        assert!(fresh.record(&current, 16_000));
        assert_eq!(fresh.len(), 1);
    }

    #[test]
    fn hot_replay_prioritizes_slow_exact_keys_without_growing_the_budget() {
        let limit = BEFORE_LIMIT + AFTER_LIMIT;
        let profile: Vec<_> = (0..limit).map(|i| Key { base: format!("{i:032x}"), quad: false }).collect();
        let quad = Key { base: profile[1].base.clone(), quad: true };
        let (plan, slow_count) = prioritize_hot(&profile, vec![
            (quad.clone(), 40), (profile[2].clone(), 60), (profile[2].clone(), 50),
        ]);
        assert_eq!(slow_count, 2);
        assert_eq!(plan.len(), limit);
        assert_eq!(&plan[..4], &[profile[2].clone(), quad, profile[0].clone(), profile[1].clone()]);
        assert_eq!(&plan[4..], &profile[3..limit - 1]);
        assert_eq!(prioritize_hot(&profile, Vec::new()), (profile, 0));
    }

    #[test]
    fn hot_inputs_release_ready_trace_and_slow_entries_before_a_missing_slow_shader() {
        let mut inputs = HotInputs::default();
        inputs.push(["shared", "late"]); // highest-ranked slow key
        inputs.push(["shared"]);        // next slow key
        inputs.push([]);                // absent creation
        inputs.push(["shared"]);        // first-use key
        inputs.push(["trace"]);         // another first-use key

        assert_eq!(inputs.wanted(), HashSet::from(["shared", "late", "trace"]));
        assert_eq!(inputs.found("shared").collect::<Vec<_>>(), [1, 3]);
        assert_eq!(inputs.found("trace").collect::<Vec<_>>(), [4]);
        assert_eq!(inputs.found("shared").next(), None);
        assert_eq!(inputs.found("late").collect::<Vec<_>>(), [0]);
    }

    #[test]
    fn preserves_first_use_order_and_exact_quad() {
        let base = "0123456789abcdef0123456789abcdef".to_owned();
        let profile = Profile {
            before: vec![Key { base: base.clone(), quad: false }],
            after: vec![Key { base, quad: true }],
        };
        let encoded = profile.encode();
        assert_eq!(Profile::decode(&encoded).unwrap(), [profile.before[0].clone(), profile.after[0].clone()]);
        assert!(Profile::decode(encoded.trim_end_matches('\n').rsplit_once('\n').unwrap().0).is_none());
        assert!(Profile::decode(&encoded.replace("quad ", "base ")).is_none());
        assert!(Profile::decode(&Profile::default().encode()).is_none());
    }

    #[test]
    fn only_replays_a_profile_for_the_same_cache() {
        let key = Key { base: "0123456789abcdef0123456789abcdef".to_owned(), quad: false };
        let profile = Profile {
            before: vec![key.clone()],
            after: vec![Key { quad: true, ..key }],
        };
        let text = profile.encode_for_cache("warm-cache-a");
        assert_eq!(Profile::decode_for_cache(&text, "warm-cache-a"), Profile::decode(&profile.encode()));
        assert!(Profile::decode_for_cache(&text, "warm-cache-b").is_none());
        assert!(Profile::decode_for_cache(&profile.encode(), "warm-cache-a").is_none());
    }
}
