//! An in-memory `omnia:keyvalue` store for the buckets `default` and
//! `second`. Batch reads and writes answer `unsupported`.

#![cfg(target_arch = "wasm32")]

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use wasip3::clocks::monotonic_clock;

wit_bindgen::generate!({
    world: "keyvalue-provider",
    path: "wit",
    with: {
        "omnia:types/types@0.1.0": generate,
        "omnia:keyvalue/types@0.1.0": generate,
    },
});

use omnia::keyvalue::types::{Conflict, Entry, Error, Lifetime, Precondition, Revision};

const DEFAULT: &str = "default";
const SECOND: &str = "second";

// a millisecond, on the monotonic clock the contract guest waits on
const NANOS_PER_MILLI: u64 = 1_000_000;

struct Provider;

export!(Provider);

impl exports::omnia::keyvalue::bucket::Guest for Provider {
    type Bucket = OpenBucket;
}

struct OpenBucket {
    state: Arc<Mutex<BucketState>>,
}

struct BucketState {
    entries: HashMap<String, Stored>,
    next_revision: u64,
}

#[derive(Clone)]
struct Stored {
    value: Vec<u8>,
    revision: String,
    // `None` never expires
    expires_at: Option<u64>,
}

impl exports::omnia::keyvalue::store::Guest for Provider {
    async fn open(name: String) -> Result<exports::omnia::keyvalue::bucket::Bucket, Error> {
        let state = bucket(&name)?;
        Ok(exports::omnia::keyvalue::bucket::Bucket::new(OpenBucket { state }))
    }
}

impl exports::omnia::keyvalue::bucket::GuestBucket for OpenBucket {
    async fn get(&self, key: String) -> Result<Option<Entry>, Error> {
        let now = monotonic_clock::now();
        let mut state = self.state.lock().expect("bucket");
        Ok(live(&mut state.entries, &key, now).map(Stored::entry))
    }

    async fn get_many(&self, _keys: Vec<String>) -> Result<Vec<Option<Entry>>, Error> {
        Err(unsupported("get-many"))
    }

    async fn exists(&self, key: String) -> Result<bool, Error> {
        let now = monotonic_clock::now();
        let mut state = self.state.lock().expect("bucket");
        Ok(live(&mut state.entries, &key, now).is_some())
    }

    async fn set(
        &self, key: String, value: Vec<u8>, lifetime: Lifetime, when: Option<Precondition>,
    ) -> Result<Result<Revision, Conflict>, Error> {
        // a zero TTL is invalid before the precondition, and writes nothing
        if ttl_millis(lifetime) == Some(0) {
            return Err(invalid("a TTL must be greater than zero"));
        }

        let now = monotonic_clock::now();
        let mut state = self.state.lock().expect("bucket");
        let existing = live(&mut state.entries, &key, now);
        if let Some(when) = when
            && !holds(&when, existing.as_ref())
        {
            return Ok(Err(Conflict {
                current: existing.map(Stored::entry),
            }));
        }

        let expires_at = match lifetime {
            Lifetime::Forever => None,
            Lifetime::TtlMs(millis) => Some(deadline(now, millis)),
            Lifetime::Keep => existing.and_then(|stored| stored.expires_at),
            Lifetime::KeepOrTtlMs(millis) => match existing {
                Some(stored) => stored.expires_at,
                None => Some(deadline(now, millis)),
            },
        };
        let revision = state.revision();
        state.entries.insert(
            key,
            Stored {
                value,
                revision: revision.clone(),
                expires_at,
            },
        );
        Ok(Ok(revision))
    }

    async fn set_many(
        &self, _entries: Vec<(String, Vec<u8>)>, _lifetime: Lifetime,
    ) -> Result<(), Error> {
        Err(unsupported("set-many"))
    }

    async fn delete(
        &self, key: String, when: Option<Revision>,
    ) -> Result<Result<(), Conflict>, Error> {
        let now = monotonic_clock::now();
        let mut state = self.state.lock().expect("bucket");
        let existing = live(&mut state.entries, &key, now);
        if let Some(revision) = when
            && existing.as_ref().map(|stored| stored.revision.as_str()) != Some(revision.as_str())
        {
            return Ok(Err(Conflict {
                current: existing.map(Stored::entry),
            }));
        }
        state.entries.remove(&key);
        Ok(Ok(()))
    }

    async fn delete_many(&self, _keys: Vec<String>) -> Result<(), Error> {
        Err(unsupported("delete-many"))
    }

    async fn increment(&self, key: String, delta: i64, ttl_ms: Option<u64>) -> Result<i64, Error> {
        if ttl_ms == Some(0) {
            return Err(invalid("a TTL must be greater than zero"));
        }

        let now = monotonic_clock::now();
        let mut state = self.state.lock().expect("bucket");
        let existing = live(&mut state.entries, &key, now);
        let base = match existing.as_ref().map(|stored| stored.value.as_slice()) {
            None => 0,
            Some(value) => decode_i64(value).ok_or_else(|| {
                invalid(format!("incrementing `{key}` by {delta}: value is not a decimal counter"))
            })?,
        };
        let incremented = base.checked_add(delta).ok_or_else(|| {
            invalid(format!("incrementing `{key}` by {delta}: adding delta overflows i64"))
        })?;
        let expires_at = match existing {
            Some(stored) => stored.expires_at,
            None => ttl_ms.map(|millis| deadline(now, millis)),
        };
        let revision = state.revision();
        state.entries.insert(
            key,
            Stored {
                value: incremented.to_string().into_bytes(),
                revision,
                expires_at,
            },
        );
        Ok(incremented)
    }
}

fn bucket(name: &str) -> Result<Arc<Mutex<BucketState>>, Error> {
    if name != DEFAULT && name != SECOND {
        return Err(Error::NotFound(format!("bucket `{name}` is not declared")));
    }
    let mut memory = memory().lock().expect("buckets");
    let state = memory.entry(name.to_owned()).or_insert_with(|| {
        Arc::new(Mutex::new(BucketState {
            entries: HashMap::new(),
            next_revision: 1,
        }))
    });
    Ok(Arc::clone(state))
}

fn memory() -> &'static Mutex<HashMap<String, Arc<Mutex<BucketState>>>> {
    static MEMORY: OnceLock<Mutex<HashMap<String, Arc<Mutex<BucketState>>>>> = OnceLock::new();
    MEMORY.get_or_init(|| Mutex::new(HashMap::new()))
}

impl BucketState {
    fn revision(&mut self) -> String {
        let revision = self.next_revision.to_string();
        self.next_revision += 1;
        revision
    }
}

impl Stored {
    fn expired(&self, now: u64) -> bool {
        self.expires_at.is_some_and(|expires_at| now >= expires_at)
    }

    fn entry(self) -> Entry {
        Entry {
            value: self.value,
            revision: self.revision,
        }
    }
}

// an expired entry is absent, and dropped so a later write creates it
fn live(entries: &mut HashMap<String, Stored>, key: &str, now: u64) -> Option<Stored> {
    let expired = entries.get(key).is_some_and(|stored| stored.expired(now));
    if expired {
        entries.remove(key);
        return None;
    }
    entries.get(key).cloned()
}

fn holds(when: &Precondition, existing: Option<&Stored>) -> bool {
    match when {
        Precondition::Absent => existing.is_none(),
        Precondition::Matches(revision) => {
            existing.is_some_and(|stored| stored.revision == *revision)
        }
    }
}

fn ttl_millis(lifetime: Lifetime) -> Option<u64> {
    match lifetime {
        Lifetime::TtlMs(millis) | Lifetime::KeepOrTtlMs(millis) => Some(millis),
        Lifetime::Forever | Lifetime::Keep => None,
    }
}

fn deadline(now: u64, millis: u64) -> u64 {
    now.saturating_add(millis.saturating_mul(NANOS_PER_MILLI))
}

// `0`, or an optional `-` and digits that do not start with `0`
fn decode_i64(value: &[u8]) -> Option<i64> {
    let digits = value.strip_prefix(b"-").unwrap_or(value);
    let canonical = value == b"0"
        || (matches!(digits.first(), Some(b'1'..=b'9')) && digits.iter().all(u8::is_ascii_digit));
    if !canonical {
        return None;
    }
    std::str::from_utf8(value).ok()?.parse().ok()
}

fn invalid(message: impl Into<String>) -> Error {
    Error::Invalid(message.into())
}

fn unsupported(method: &str) -> Error {
    Error::Unsupported(format!("`{method}` is not served"))
}
