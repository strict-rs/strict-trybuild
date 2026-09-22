//! The cross-process build lock that serializes trybuild runs sharing the
//! generated project directory.
//!
//! Two layers cooperate: a process-global mutex coordinates `#[test]` functions
//! within one test binary, and a best-effort lockfile — whose mtime is bumped
//! by a background thread — coordinates separate test binaries.

use std::fs;
use std::fs::File;
use std::fs::FileTimes;
use std::fs::OpenOptions;
use std::io;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::thread;
use std::time::Duration;
use std::time::SystemTime;

use chrono::DateTime;
use chrono::TimeDelta;
use chrono::Utc;
use parking_lot::Mutex;
use parking_lot::MutexGuard;

use crate::internal::error::Result;
use crate::internal::sys::SysError;

/// Process-global mutex coordinating `#[test]` functions within one binary.
static LOCK: Mutex<()> = Mutex::new(());

/// The acquired build lock, releasing both layers when dropped.
pub(in crate::internal) struct Lock {
  /// Holds the cross-process lockfile, if one could be taken.
  lockfile:            FileLock,
  /// Holds the process-global mutex until the file lock has been released.
  _intraprocess_guard: MutexGuard<'static, ()>,
}

/// The cross-process half of the lock: a best-effort lockfile coordinating
/// *different* test binaries.
enum FileLock {
  /// No lockfile taken (file-based locking unavailable); not coordinating.
  NotLocked,
  /// Holding a lockfile, kept fresh by a background poll thread.
  Locked {
    /// Path to the lockfile, removed on drop.
    path: PathBuf,
    /// Signals the poll thread to stop.
    done: Arc<AtomicBool>,
  },
}

impl Lock {
  /// Acquires both lock layers.
  #[allow(
    clippy::single_call_fn,
    reason = "lock acquisition atomically combines the process-local mutex with the cross-process lockfile lifetime"
  )]
  pub(in crate::internal) fn acquire(path: impl AsRef<Path>) -> Result<Self> {
    let intraprocess_guard = LOCK.lock();
    Ok(Self {
      lockfile:            FileLock::acquire(path)?,
      _intraprocess_guard: intraprocess_guard,
    })
  }
}

impl FileLock {
  /// Takes the lockfile and spawns the background mtime-refresh thread,
  /// falling back to [`FileLock::NotLocked`] if a lockfile cannot be created.
  #[allow(
    clippy::single_call_fn,
    reason = "file-lock acquisition owns lockfile creation, degraded no-lock behavior, and the detached freshness worker lifecycle"
  )]
  fn acquire(path: impl AsRef<Path>) -> Result<Self> {
    let owned_path = path.as_ref().to_owned();
    let Some(lockfile) = create(&owned_path) else {
      return Ok(Self::NotLocked);
    };
    let done = Arc::new(AtomicBool::new(false));
    let thread = thread::Builder::new().name("trybuild-flock".to_owned());
    // The poll thread is detached: it observes `done` and exits on its own,
    // so the join handle is bound and dropped here rather than joined (joining
    // would add latency to every lock release).
    let _poll_thread = thread
      .spawn({
        let thread_done = Arc::clone(&done);
        move || poll(&lockfile, &thread_done)
      })
      .map_err(SysError::Io)?;
    Ok(Self::Locked {
      path: owned_path,
      done,
    })
  }
}

impl Drop for Lock {
  fn drop(&mut self) {
    // Release the file lock while the in-process mutex is still held.
    self.lockfile = FileLock::NotLocked;
  }
}

impl Drop for FileLock {
  fn drop(&mut self) {
    if let &mut Self::Locked {
      ref path,
      ref done,
    } = self
    {
      done.store(true, Ordering::Release);
      // Best-effort cleanup of the lockfile as the lock is released.
      let _removed = fs::remove_file(path);
    }
  }
}

/// Creates the lockfile, busting a stale or future-dated one and otherwise
/// waiting briefly for the current holder to finish.
///
/// Returns `None` if file-based locking is unavailable.
#[allow(
  clippy::single_call_fn,
  reason = "lockfile creation enforces the stale-or-future timestamp recovery loop and bounded retry cadence"
)]
fn create(path: &Path) -> Option<File> {
  loop {
    match OpenOptions::new().write(true).create_new(true).open(path) {
      // Acquired lock by creating lockfile.
      Ok(lockfile) => return Some(lockfile),
      // Lock is already held by another test.
      Err(io_error) if io_error.kind() == io::ErrorKind::AlreadyExists => {}
      // File based locking isn't going to work for some reason.
      Err(_io_error) => return None,
    }

    // Check whether it's okay to bust the lock.
    let metadata = match fs::metadata(path) {
      Ok(metadata) => metadata,
      // Other holder of the lock finished. Retry.
      Err(io_error) if io_error.kind() == io::ErrorKind::NotFound => continue,
      Err(_io_error) => return None,
    };

    let Ok(system_time) = metadata.modified() else {
      return None;
    };

    let modified = DateTime::<Utc>::from(system_time);
    let now = Utc::now();
    let skew = TimeDelta::milliseconds(1500);
    let stale = now.checked_sub_signed(skew).is_some_and(|cutoff| modified < cutoff);
    let future = now.checked_add_signed(skew).is_some_and(|cutoff| cutoff < modified);
    if stale || future {
      match fs::remove_file(path) {
        Ok(()) => continue,
        Err(io_error) if io_error.kind() == io::ErrorKind::NotFound => continue,
        Err(_io_error) => return None,
      }
    }

    // Try again shortly.
    thread::sleep(Duration::from_millis(500));
  }
}

/// Background thread body: periodically bumps the lockfile's mtime so other
/// processes can tell the lock is still held, until `done` is set.
#[allow(
  clippy::single_call_fn,
  reason = "the freshness worker maintains lockfile modification time until release or filesystem failure"
)]
fn poll(lockfile: &File, done: &AtomicBool) {
  loop {
    thread::sleep(Duration::from_millis(500));
    let times = FileTimes::new().set_modified(SystemTime::from(Utc::now()));
    if done.load(Ordering::Acquire) || lockfile.set_times(times).is_err() {
      return;
    }
  }
}

#[cfg(test)]
mod tests {
  /// Acquisition outcomes after required releases, plus filesystem observations.
  type LockLifecycle<const ACQUIRED: usize> = (TempDir, [Result<MetadataObservation>; ACQUIRED], MetadataObservation);
  use std::fs::FileTimes;
  use std::result::Result as StdResult;
  use std::sync::atomic::AtomicBool;
  use std::time::SystemTime;

  use chrono::Utc;
  use strict_test_support::TempDir;
  use strict_test_support::TestFailure;
  use strict_test_support::ensure_that;

  use super::*;
  use crate::internal::test_support::TestResult;

  /// Complete filesystem observation, including native absence or metadata errors.
  type MetadataObservation = io::Result<fs::Metadata>;
  /// Lockfile acquisition results, seed owners, and the opened-file observation.
  type Acquisitions = (TempDir, PathBuf, [Option<File>; 3], [File; 2], Option<MetadataObservation>);
  /// Waiting acquisition and the holder thread's native completion.
  type WaitObservation = (TempDir, PathBuf, Option<File>, thread::Result<()>, Option<MetadataObservation>);
  /// Refresh completion, timestamp observation, and the live stop signal.
  type RefreshObservation = (
    TempDir,
    PathBuf,
    thread::Result<()>,
    MetadataObservation,
    Option<io::Result<SystemTime>>,
    SystemTime,
    Arc<AtomicBool>,
  );

  /// Observe the lockfile while held, then release before the caller reacquires.
  fn acquire_observe_release(path: &Path) -> Result<MetadataObservation> {
    Lock::acquire(path).map(|lock| {
      let held = fs::metadata(path);
      drop(lock);
      held
    })
  }

  fn set_modified(file: &File, modified: SystemTime) -> StdResult<(), TestFailure> {
    let times = FileTimes::new().set_modified(modified);
    file.set_times(times).map_err(|source| TestFailure::Io {
      context: "lockfile timestamp can be set",
      source,
    })
  }

  #[test]
  fn create_acquires_free_stale_and_future_lockfiles() -> TestResult<Acquisitions> {
    let fixture = TempDir::new("flock-create")?;
    let free = fixture.child("free.lock");
    let stale = fixture.child("stale.lock");
    let future = fixture.child("future.lock");

    let free_lock = create(&free);
    let stale_lock = File::create(&stale).map_err(|source| TestFailure::Io {
      context: "stale lockfile can be seeded",
      source,
    })?;
    let future_lock = File::create(&future).map_err(|source| TestFailure::Io {
      context: "future lockfile can be seeded",
      source,
    })?;
    let now = SystemTime::from(Utc::now());
    let stale_time = now.checked_sub(Duration::from_secs(4)).unwrap_or(SystemTime::UNIX_EPOCH);
    let future_time = now.checked_add(Duration::from_hours(1)).unwrap_or(SystemTime::UNIX_EPOCH);
    set_modified(&stale_lock, stale_time)?;
    set_modified(&future_lock, future_time)?;

    let stale_acquired = create(&stale);
    let future_acquired = create(&future);
    let metadata = free_lock.as_ref().map(File::metadata);
    ensure_that(
      (
        fixture,
        free,
        [free_lock, stale_acquired, future_acquired],
        [stale_lock, future_lock],
        metadata,
      ),
      "free, stale, and future lockfiles can be acquired and remain open",
      |observation| {
        let checked_free = &observation.1;
        let checked_locks = &observation.2;
        let checked_metadata = &observation.4;

        checked_free.exists() && checked_locks.iter().all(Option::is_some) && checked_metadata.as_ref().is_some_and(StdResult::is_ok)
      },
    )
    .map(drop)
    .map_err(Into::into)
  }

  #[test]
  fn create_declines_uncreatable_lock_paths() -> TestResult<(TempDir, Option<File>)> {
    let fixture = TempDir::new("flock-missing")?;
    let missing_parent = fixture.child("missing").join("lock");

    let acquired = create(&missing_parent);
    ensure_that(
      (fixture, acquired),
      "file locking is skipped when its parent does not exist",
      |observation| {
        let checked_acquired = &observation.1;
        checked_acquired.is_none()
      },
    )
    .map(drop)
    .map_err(Into::into)
  }

  #[test]
  fn create_waits_for_active_lock_release() -> TestResult<WaitObservation> {
    let fixture = TempDir::new("flock-wait")?;
    let path = fixture.child("held.lock");
    let held = File::create(&path).map_err(|source| TestFailure::Io {
      context: "held lockfile can be seeded",
      source,
    })?;
    let release_path = path.clone();
    let release = thread::spawn(move || {
      thread::sleep(Duration::from_millis(200));
      drop(held);
      let _removed = fs::remove_file(release_path);
    });

    let acquired = create(&path);
    let release_finished = release.join();
    let metadata = acquired.as_ref().map(File::metadata);
    ensure_that(
      (fixture, path, acquired, release_finished, metadata),
      "waiting acquisition recreates and owns the released lockfile",
      |observation| {
        let checked_path = &observation.1;
        let checked_acquired = &observation.2;
        let checked_release = &observation.3;
        let checked_metadata = &observation.4;

        checked_release.is_ok()
          && checked_path.exists()
          && checked_acquired.is_some()
          && checked_metadata.as_ref().is_some_and(StdResult::is_ok)
      },
    )
    .map(drop)
    .map_err(Into::into)
  }

  #[test]
  fn poll_stops_when_signalled() -> TestResult<(TempDir, File, AtomicBool, MetadataObservation)> {
    let fixture = TempDir::new("flock-poll")?;
    let path = fixture.child("poll.lock");
    let lockfile = File::create(&path).map_err(|source| TestFailure::Io {
      context: "poll lockfile can be created",
      source,
    })?;
    let done = AtomicBool::new(true);

    poll(&lockfile, &done);

    let metadata = fs::metadata(&path);
    ensure_that(
      (fixture, lockfile, done, metadata),
      "a signalled poll leaves the lockfile intact",
      |observation| {
        let checked_metadata = &observation.3;
        checked_metadata.is_ok()
      },
    )
    .map(drop)
    .map_err(Into::into)
  }

  #[test]
  fn poll_refreshes_lockfile_until_signalled() -> TestResult<RefreshObservation> {
    let fixture = TempDir::new("flock-poll-refresh")?;
    let path = fixture.child("poll-refresh.lock");
    let lockfile = File::create(&path).map_err(|source| TestFailure::Io {
      context: "poll-refresh lockfile can be created",
      source,
    })?;
    let old_time = SystemTime::from(Utc::now())
      .checked_sub(Duration::from_secs(4))
      .unwrap_or(SystemTime::UNIX_EPOCH);
    set_modified(&lockfile, old_time)?;
    let done = Arc::new(AtomicBool::new(false));
    let thread_done = Arc::clone(&done);
    let refresh = thread::spawn(move || poll(&lockfile, &thread_done));

    thread::sleep(Duration::from_millis(650));
    done.store(true, Ordering::Release);
    let refresh_finished = refresh.join();
    let metadata = fs::metadata(&path);
    let refreshed = metadata.as_ref().ok().map(fs::Metadata::modified);
    ensure_that(
      (fixture, path, refresh_finished, metadata, refreshed, old_time, done),
      "poll refreshes lockfile timestamps until signalled",
      |observation| {
        let checked_path = &observation.1;
        let checked_refresh = &observation.2;
        let checked_metadata = &observation.3;
        let checked_refreshed = &observation.4;
        let checked_old_time = observation.5;

        checked_refresh.is_ok()
          && checked_metadata.is_ok()
          && checked_refreshed
            .as_ref()
            .is_some_and(|timestamp| timestamp.as_ref().is_ok_and(|value| checked_old_time < *value))
          && checked_path.exists()
      },
    )
    .map(drop)
    .map_err(Into::into)
  }

  #[cfg(unix)]
  #[test]
  fn poll_stops_when_timestamp_refresh_fails() -> TestResult<(File, io::Result<()>, AtomicBool)> {
    let lockfile = File::open("/dev/null").map_err(|source| TestFailure::Io {
      context: "unix null device can be opened",
      source,
    })?;
    let times = FileTimes::new().set_modified(SystemTime::from(Utc::now()));
    let refresh = lockfile.set_times(times);
    let done = AtomicBool::new(refresh.is_ok());
    poll(&lockfile, &done);
    ensure_that(
      (lockfile, refresh, done),
      "poll preserves the signal on timestamp failure and safely stops when pre-signalled",
      |observation| {
        let checked_refresh = &observation.1;
        let checked_done = &observation.2;
        checked_done.load(Ordering::Acquire) == checked_refresh.is_ok()
      },
    )
    .map(drop)
    .map_err(Into::into)
  }

  #[test]
  fn lock_acquire_removes_lockfile_on_drop() -> TestResult<LockLifecycle<1>> {
    let fixture = TempDir::new("flock-acquire")?;
    let path = fixture.child("held.lock");
    let observed_acquisition = acquire_observe_release(&path);
    let released = fs::metadata(&path);
    ensure_that(
      (fixture, [observed_acquisition], released),
      "acquiring creates the lockfile and dropping removes it",
      |observation| {
        let acquisitions = &observation.1;
        let released_metadata = &observation.2;
        acquisitions
          .iter()
          .all(|acquisition| acquisition.as_ref().is_ok_and(StdResult::is_ok))
          && released_metadata
            .as_ref()
            .is_err_and(|error| error.kind() == io::ErrorKind::NotFound)
      },
    )
    .map(drop)
    .map_err(Into::into)
  }

  #[test]
  fn lock_acquire_falls_back_when_lockfile_is_unavailable() -> TestResult<LockLifecycle<1>> {
    let fixture = TempDir::new("flock-unavailable")?;
    let unavailable = fixture.child("missing").join("lock");

    let observed_acquisition = acquire_observe_release(&unavailable);
    let released = fs::metadata(&unavailable);
    ensure_that(
      (fixture, [observed_acquisition], released),
      "fallback acquisition and release leave the unavailable path untouched",
      |observation| {
        let acquisitions = &observation.1;
        let released_metadata = &observation.2;
        acquisitions.iter().all(|acquisition| {
          acquisition
            .as_ref()
            .is_ok_and(|metadata| metadata.as_ref().is_err_and(|error| error.kind() == io::ErrorKind::NotFound))
        }) && released_metadata
          .as_ref()
          .is_err_and(|error| error.kind() == io::ErrorKind::NotFound)
      },
    )
    .map(drop)
    .map_err(Into::into)
  }

  #[test]
  fn lock_can_be_reacquired_after_drop() -> TestResult<LockLifecycle<2>> {
    let fixture = TempDir::new("flock-reacquire")?;
    let path = fixture.child("reacquired.lock");
    let first = acquire_observe_release(&path);
    let second = acquire_observe_release(&path);
    let released = fs::metadata(&path);
    ensure_that(
      (fixture, [first, second], released),
      "both acquisitions create a lockfile and final release removes it",
      |observation| {
        let acquisitions = &observation.1;
        let released_metadata = &observation.2;
        acquisitions
          .iter()
          .all(|acquisition| acquisition.as_ref().is_ok_and(StdResult::is_ok))
          && released_metadata
            .as_ref()
            .is_err_and(|error| error.kind() == io::ErrorKind::NotFound)
      },
    )
    .map(drop)
    .map_err(Into::into)
  }
}
