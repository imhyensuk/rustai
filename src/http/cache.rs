//! Pages kept on disk between runs.
//!
//! Off unless a directory is given, because it writes down what was read. It
//! is a cache in the plain sense: anything unreadable, expired or unwritable is
//! a miss, and never an error.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use super::{Page, write_private};
use crate::error::{Error, Result};

const EXTENSION: &str = "rustai-page";

#[derive(Debug, Clone)]
pub(super) struct Cache {
    dir: PathBuf,
    ttl: Duration,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Entry<P> {
    /// The file name is only a hash of this.
    key: String,
    page: P,
}

impl Cache {
    /// Open a directory, creating it and clearing out what has expired.
    pub(super) fn open(dir: &Path, ttl: Duration) -> Result<Self> {
        std::fs::create_dir_all(dir)
            .map_err(|e| Error::Config(format!("could not create {}: {e}", dir.display())))?;
        let cache = Cache { dir: dir.to_path_buf(), ttl };
        for file in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = file.path();
            if path.extension().is_some_and(|e| e == EXTENSION) && !cache.is_fresh(&path) {
                let _ = std::fs::remove_file(path);
            }
        }
        Ok(cache)
    }

    fn is_fresh(&self, path: &Path) -> bool {
        std::fs::metadata(path)
            .and_then(|m| m.modified())
            // A time in the future is a clock that moved; do not trust it.
            .is_ok_and(|t| SystemTime::now().duration_since(t).is_ok_and(|age| age < self.ttl))
    }

    fn path(&self, key: &str) -> PathBuf {
        let mut hasher = DefaultHasher::new();
        key.hash(&mut hasher);
        self.dir.join(format!("{:016x}.{EXTENSION}", hasher.finish()))
    }

    pub(super) fn get(&self, key: &str) -> Option<Page> {
        let path = self.path(key);
        if !self.is_fresh(&path) {
            return None;
        }
        let entry: Entry<Page> = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
        (entry.key == key).then_some(entry.page)
    }

    pub(super) fn put(&self, key: &str, page: &Page) {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let Ok(json) = serde_json::to_vec(&Entry { key: key.to_string(), page }) else { return };
        // Written aside and renamed, so a reader never sees half a page.
        let unique = format!("{}-{}.tmp", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
        let aside = self.dir.join(unique);
        if write_private(&aside, &json)
            .and_then(|()| std::fs::rename(&aside, self.path(key)))
            .is_err()
        {
            let _ = std::fs::remove_file(aside);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(body: &str) -> Page {
        Page {
            url: "https://a.dev/".into(),
            final_url: "https://a.dev/".into(),
            status: 200,
            content_type: None,
            body: body.into(),
            elapsed_ms: 7,
            rendered: false,
        }
    }

    #[test]
    fn pages_are_kept_until_they_expire() {
        let dir = std::env::temp_dir().join(format!("rustai-cache-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let cache = Cache::open(&dir, Duration::from_millis(400)).unwrap();
        assert!(cache.get("a").is_none());
        cache.put("a", &page("본문"));
        assert_eq!(cache.get("a").unwrap().body, "본문");
        assert!(cache.get("b").is_none());

        // Two keys that hash alike must not answer for each other.
        std::fs::copy(cache.path("a"), cache.path("b")).unwrap();
        assert!(cache.get("b").is_none());
        // Nor may a damaged file.
        std::fs::write(cache.path("c"), "{").unwrap();
        assert!(cache.get("c").is_none());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(cache.path("a")).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }

        // Somebody else's file in the same directory is not ours to delete.
        std::fs::write(dir.join("notes.txt"), "keep").unwrap();
        std::thread::sleep(Duration::from_millis(500));
        assert!(cache.get("a").is_none(), "served after expiry");
        Cache::open(&dir, Duration::from_millis(400)).unwrap();
        let left: Vec<_> =
            std::fs::read_dir(&dir).unwrap().flatten().map(|f| f.file_name()).collect();
        assert_eq!(left, ["notes.txt"]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
