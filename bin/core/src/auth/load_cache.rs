//! A short lived cache of one value loaded from the database, for
//! the listings the auth server asks for on unauthenticated
//! requests (login providers on `GetLoginOptions`, trusted issuers
//! on every token exchange).

use std::{
  sync::{
    RwLock,
    atomic::{AtomicU64, Ordering},
  },
  time::{Duration, Instant},
};

pub struct LoadCache<T> {
  ttl: Duration,
  entry: RwLock<Option<(Instant, T)>>,
  /// Bumped by every [Self::invalidate]: a load that started
  /// before a write must not store its (pre-write) result after it.
  generation: AtomicU64,
  /// Concurrent misses await one load instead of each hitting the
  /// database.
  loading: tokio::sync::Mutex<()>,
}

impl<T> LoadCache<T> {
  /// Writes through the app drop the cache right away, so `ttl`
  /// only bounds how long a change made elsewhere (directly on the
  /// database) goes unnoticed.
  pub const fn new(ttl: Duration) -> LoadCache<T> {
    LoadCache {
      ttl,
      entry: RwLock::new(None),
      generation: AtomicU64::new(0),
      loading: tokio::sync::Mutex::const_new(()),
    }
  }

  /// Drops the cached value (running its `Drop`).
  pub fn invalidate(&self) {
    self.generation.fetch_add(1, Ordering::SeqCst);
    *self.entry.write().unwrap_or_else(|e| e.into_inner()) = None;
  }

  /// Reads the cached value, if fresh. Callers clone only what
  /// `read` picks.
  pub fn read<R>(&self, read: impl FnOnce(&T) -> R) -> Option<R> {
    self
      .entry
      .read()
      .unwrap_or_else(|e| e.into_inner())
      .as_ref()
      .filter(|(loaded_at, _)| loaded_at.elapsed() < self.ttl)
      .map(|(_, value)| read(value))
  }

  /// [Self::read], loading (and caching) the value on a miss.
  ///
  /// The cached value is dropped once it expires, not just hidden
  /// until the next load replaces it: what is cached may be secret
  /// (decrypted client secrets, wiped on drop), and must not sit in
  /// memory for as long as nobody happens to ask again.
  pub async fn read_or_load<R, F>(
    &'static self,
    load: impl FnOnce() -> F,
    read: impl Fn(&T) -> R,
  ) -> mogh_error::Result<R>
  where
    T: Send + Sync,
    F: Future<Output = mogh_error::Result<T>>,
  {
    if let Some(read) = self.read(&read) {
      return Ok(read);
    }
    let _loading = self.loading.lock().await;
    // The load ahead of us may have finished while we waited.
    if let Some(read) = self.read(&read) {
      return Ok(read);
    }
    let generation = self.generation.load(Ordering::SeqCst);
    let value = load().await?;
    let result = read(&value);
    let mut entry =
      self.entry.write().unwrap_or_else(|e| e.into_inner());
    // Checked under the write lock invalidate also takes.
    if self.generation.load(Ordering::SeqCst) == generation {
      *entry = Some((Instant::now(), value));
      tokio::spawn(self.drop_expired());
    }
    Ok(result)
  }

  /// Drops the entry once its ttl is over, unless a newer one took
  /// its place (that one has its own sweep).
  async fn drop_expired(&'static self) {
    tokio::time::sleep(self.ttl).await;
    let mut entry =
      self.entry.write().unwrap_or_else(|e| e.into_inner());
    if entry
      .as_ref()
      .is_some_and(|(loaded_at, _)| loaded_at.elapsed() >= self.ttl)
    {
      *entry = None;
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  const SECS_60: Duration = Duration::from_secs(60);

  /// The caches are statics in the app.
  fn leak<T>(cache: LoadCache<T>) -> &'static LoadCache<T> {
    Box::leak(Box::new(cache))
  }

  /// An expired value is dropped (running its `Drop`, which wipes
  /// cached secrets), not merely hidden from readers.
  #[tokio::test]
  async fn expired_values_are_dropped() {
    use std::sync::atomic::AtomicBool;
    static DROPPED: AtomicBool = AtomicBool::new(false);
    struct Secret;
    impl Drop for Secret {
      fn drop(&mut self) {
        DROPPED.store(true, Ordering::SeqCst);
      }
    }
    let cache =
      leak(LoadCache::<Secret>::new(Duration::from_millis(100)));
    cache
      .read_or_load(|| async { Ok(Secret) }, |_| ())
      .await
      .unwrap();
    assert!(!DROPPED.load(Ordering::SeqCst));
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(DROPPED.load(Ordering::SeqCst));
  }

  #[tokio::test]
  async fn loads_once_until_invalidated() {
    let cache = leak(LoadCache::<Vec<u32>>::new(SECS_60));
    assert!(cache.read(|value| value.len()).is_none());
    let load = |value: u32| move || async move { Ok(vec![value]) };
    let first = cache.read_or_load(load(1), Vec::clone).await;
    assert_eq!(first.unwrap(), [1]);
    // Served from memory: the loader is not consulted.
    let second = cache.read_or_load(load(2), Vec::clone).await;
    assert_eq!(second.unwrap(), [1]);
    cache.invalidate();
    let third = cache.read_or_load(load(3), Vec::clone).await;
    assert_eq!(third.unwrap(), [3]);
  }

  #[tokio::test]
  async fn expired_and_failed_loads_are_not_served() {
    let cache = leak(LoadCache::<u32>::new(Duration::ZERO));
    cache
      .read_or_load(|| async { Ok(1) }, |value| *value)
      .await
      .unwrap();
    assert!(cache.read(|value| *value).is_none());

    let cache = leak(LoadCache::<u32>::new(SECS_60));
    let failed = cache
      .read_or_load(
        || async {
          Err(mogh_error::anyhow::anyhow!("database down").into())
        },
        |value| *value,
      )
      .await;
    assert!(failed.is_err());
    assert!(cache.read(|value| *value).is_none());
  }

  /// A write landing while a load is in flight wins: the load's
  /// (pre-write) result is returned to its caller, never cached.
  #[tokio::test]
  async fn a_load_never_caches_over_an_invalidation() {
    let cache = leak(LoadCache::<u32>::new(SECS_60));
    let stale = cache
      .read_or_load(
        || async {
          cache.invalidate();
          Ok(1)
        },
        |value| *value,
      )
      .await;
    assert_eq!(stale.unwrap(), 1);
    assert!(cache.read(|value| *value).is_none());
  }
}
