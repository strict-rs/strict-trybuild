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
use std::iter;
use std::path::Path;
use std::path::PathBuf;
use std::result::Result as StdResult;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::thread;
use std::time::Duration;
use std::time::SystemTime;

use chrono::Utc;
use parking_lot::Mutex;
use parking_lot::MutexGuard;

use crate::internal::error::Result;
use crate::internal::error::TryBuildError;
use crate::internal::sys::SysError;

/// Process-global mutex coordinating `#[test]` functions within one binary.
static LOCK: Mutex<()> = Mutex::new(());

/// Delay between lock acquisition retries and between heartbeat samples.
const RETRY_INTERVAL: Duration = Duration::from_millis(500);

/// Maximum past or future difference accepted for a live lockfile timestamp.
const LOCK_TIME_TOLERANCE: Duration = Duration::from_millis(1500);

/// Failure to obtain the native wall time used to evaluate a lockfile.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum LockClockError {
  /// The current UTC time could not be sampled.
  #[error(transparent)]
  Sample(#[from] chrono::ClockError),
  /// The sampled instant could not be represented by the host clock type.
  #[error(transparent)]
  ToSystemTime(#[from] chrono::SystemTimeRangeError<Utc>),
}

/// The current wall time as a native filesystem timestamp, or its original failure.
type WallTimeResult = StdResult<SystemTime, LockClockError>;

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
    let Some(lockfile) = create(&owned_path, sample_wall_time)? else {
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
        move || {
          poll(
            &thread_done,
            || refresh_from_sample(&lockfile, sample_wall_time()),
            iter::repeat_with(|| thread::sleep(RETRY_INTERVAL)),
          );
        }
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

/// Obtain the current UTC sample and convert it to the filesystem timestamp type.
fn sample_wall_time() -> WallTimeResult {
  SystemTime::try_from(Utc::try_now()?).map_err(LockClockError::from)
}

/// A holder is presumed stale if its timestamp differs too far in either direction.
#[allow(
  clippy::single_call_fn,
  reason = "the lock freshness predicate owns the symmetric tolerance for stale and future filesystem timestamps"
)]
fn outside_lock_time_tolerance(now: SystemTime, modified: SystemTime) -> bool {
  let difference = now.duration_since(modified).unwrap_or_else(|before| before.duration());
  difference > LOCK_TIME_TOLERANCE
}

/// Inspect the competing lockfile and remove it if its timestamp has expired.
#[allow(
  clippy::single_call_fn,
  reason = "lockfile inspection orders the metadata, clock sample, and eviction while retaining their native failure causes"
)]
fn evict_expired_lockfile(path: &Path, sample_time: &mut impl FnMut() -> WallTimeResult) -> Result<bool> {
  let modified = fs::metadata(path)
    .and_then(|metadata| metadata.modified())
    .map_err(SysError::Io)?;
  let now = sample_time().map_err(|source| TryBuildError::LockClock {
    path: path.to_owned(),
    source,
  })?;
  let expired = outside_lock_time_tolerance(now, modified);
  if expired {
    fs::remove_file(path).map_err(SysError::Io)?;
  }
  Ok(expired)
}

/// Creates the lockfile, busting a stale or future-dated one and otherwise
/// waiting briefly for the current holder to finish.
///
/// Returns `Ok(None)` if file-based locking is unavailable. A clock failure
/// while evaluating a competing lockfile leaves that file in place.
#[allow(
  clippy::single_call_fn,
  reason = "lockfile creation enforces the stale-or-future timestamp recovery loop and bounded retry cadence"
)]
fn create(path: &Path, mut sample_time: impl FnMut() -> WallTimeResult) -> Result<Option<File>> {
  loop {
    match OpenOptions::new().write(true).create_new(true).open(path) {
      // Acquired lock by creating lockfile.
      Ok(lockfile) => return Ok(Some(lockfile)),
      // Lock is already held by another test.
      Err(io_error) if io_error.kind() == io::ErrorKind::AlreadyExists => {}
      // File based locking isn't going to work for some reason.
      Err(_io_error) => return Ok(None),
    }

    match evict_expired_lockfile(path, &mut sample_time) {
      Ok(true) => {}
      Ok(false) => thread::sleep(RETRY_INTERVAL),
      // The holder finished during inspection or eviction. Retry the open.
      Err(TryBuildError::Sys(SysError::Io(error))) if error.kind() == io::ErrorKind::NotFound => {}
      Err(TryBuildError::Sys(SysError::Io(_))) => return Ok(None),
      Err(error) => return Err(error),
    }
  }
}

/// Run scheduled lockfile refreshes until release or a filesystem failure.
#[allow(
  clippy::single_call_fn,
  reason = "the freshness worker maintains lockfile modification time until release or filesystem failure"
)]
fn poll(done: &AtomicBool, mut refresh: impl FnMut() -> io::Result<()>, ticks: impl Iterator<Item = ()>) {
  for () in ticks {
    if done.load(Ordering::Acquire) {
      return;
    }
    if refresh().is_err() {
      return;
    }
  }
}

/// Apply a sampled timestamp, leaving the previous timestamp intact when the clock fails.
#[allow(
  clippy::single_call_fn,
  reason = "a refresh tick owns the policy for unavailable samples separately from the worker's timing and stop signal"
)]
fn refresh_from_sample(lockfile: &File, sample: WallTimeResult) -> io::Result<()> {
  match sample {
    Ok(now) => lockfile.set_times(FileTimes::new().set_modified(now)),
    Err(_clock_error) => Ok(()),
  }
}

#[cfg(test)]
mod tests {
  use std::array;
  use std::io::Write as _;

  use strict_standard::ClockError;
  use strict_test_support::ComparisonFailure;
  use strict_test_support::TempDir;
  use strict_test_support::TestFailure;
  use strict_test_support::ensure_eq;
  use strict_test_support::ensure_that;

  use super::*;
  use crate::internal::test_support::TestError;
  use crate::internal::test_support::TestResult;

  /// Complete filesystem observation, including native absence or metadata errors.
  type MetadataObservation = io::Result<fs::Metadata>;
  /// Acquisition outcomes after required releases, plus filesystem observations.
  type LockLifecycle<const ACQUIRED: usize> = (TempDir, [Result<MetadataObservation>; ACQUIRED], MetadataObservation);
  /// Native lockfile acquisition or its failure.
  type Acquisition = Result<Option<File>>;
  /// Lockfile acquisition results, seed owners, and the opened-file observation.
  type Acquisitions = (TempDir, PathBuf, [Acquisition; 3], [File; 2], Option<MetadataObservation>);
  /// Waiting acquisition and the holder thread's native completion.
  type WaitObservation = (TempDir, PathBuf, Acquisition, thread::Result<()>, Option<MetadataObservation>);
  /// Contention failure together with the existing lockfile's path and contents.
  type RejectedAcquisition = (TempDir, PathBuf, Acquisition, io::Result<Vec<u8>>);
  /// Acquisition following a change to the existing lockfile during its inspection.
  type ContentionObservation = (TempDir, PathBuf, Option<io::Result<()>>, Acquisition);
  /// The timestamps recorded before and after the scripted refresh ticks.
  type RefreshObservation = (TempDir, File, Vec<io::Result<SystemTime>>, io::Result<SystemTime>, SystemTime);
  /// Freshness decisions for a past and future timestamp at each offset.
  type ToleranceObservation = [Option<[bool; 2]>; 3];
  /// Newly acquired file contents and the timestamp before and after its first observed refresh.
  type Heartbeat = (io::Result<Vec<u8>>, io::Result<SystemTime>, Option<io::Result<SystemTime>>);
  /// Acquisition and heartbeat evidence followed by the observation after release.
  type HeartbeatLifecycle = (TempDir, Result<Heartbeat>, MetadataObservation);

  /// Observe the lockfile while held, then release it before returning the observation.
  fn acquire_observe_release<Observation>(path: &Path, observe: impl FnOnce() -> Observation) -> Result<Observation> {
    Lock::acquire(path).map(|lock| {
      let observed = observe();
      drop(lock);
      observed
    })
  }

  fn set_modified(file: &File, modified: SystemTime) -> StdResult<(), TestFailure> {
    let times = FileTimes::new().set_modified(modified);
    file.set_times(times).map_err(|source| TestFailure::Io {
      context: "lockfile timestamp can be set",
      source,
    })
  }

  /// A native clock acquisition failure supplied to the lock protocol.
  fn unavailable_wall_time() -> WallTimeResult {
    Err(chrono::ClockError::from(ClockError::Unavailable).into())
  }

  /// Retain the metadata result for a successfully opened lockfile.
  fn opened_metadata(acquired: &Acquisition) -> Option<MetadataObservation> {
    acquired.as_ref().ok().and_then(Option::as_ref).map(File::metadata)
  }

  /// Read the modification timestamp from the actual lockfile handle.
  fn modified_time(file: &File) -> io::Result<SystemTime> {
    file.metadata().and_then(|metadata| metadata.modified())
  }

  /// Identify native evidence that a lockfile did not exist at the recorded path.
  fn is_absent(metadata: &MetadataObservation) -> bool {
    metadata.as_ref().is_err_and(|error| error.kind() == io::ErrorKind::NotFound)
  }

  /// Prepare an expired lock and modify its path between inspection and eviction.
  fn change_expired_lockfile(
    change: impl Fn(&Path) -> io::Result<()>,
  ) -> StdResult<ContentionObservation, TestError<ContentionObservation>> {
    let fixture = TempDir::new("flock-expired")?;
    let path = fixture.child("expired.lock");
    let file = File::create(&path)?;
    let now = modified_time(&file)?;
    set_modified(&file, SystemTime::UNIX_EPOCH)?;
    drop(file);

    let mut mutation = None;
    let acquired = create(&path, || {
      mutation = Some(change(&path));
      Ok(now)
    });
    Ok((fixture, path, mutation, acquired))
  }

  #[test]
  fn tolerance_is_inclusive_in_both_directions() -> StdResult<(), ComparisonFailure<ToleranceObservation, ToleranceObservation>> {
    let epoch = SystemTime::UNIX_EPOCH;
    let observed = [1499, 1500, 1501].map(|milliseconds| {
      epoch.checked_add(Duration::from_millis(milliseconds)).map(|timestamp| {
        [
          outside_lock_time_tolerance(timestamp, epoch),
          outside_lock_time_tolerance(epoch, timestamp),
        ]
      })
    });
    ensure_eq(
      observed,
      [Some([false; 2]), Some([false; 2]), Some([true; 2])],
      "timestamps inside and on the tolerance boundary stay live in both directions",
    )
    .map(drop)
  }

  #[test]
  fn create_acquires_free_stale_and_future_lockfiles() -> TestResult<Acquisitions> {
    let fixture = TempDir::new("flock-create")?;
    let free = fixture.child("free.lock");
    let stale = fixture.child("stale.lock");
    let future = fixture.child("future.lock");

    let free_lock = create(&free, unavailable_wall_time);
    let stale_lock = File::create(&stale)?;
    let future_lock = File::create(&future)?;
    let now = modified_time(&stale_lock)?;
    let stale_time = now.checked_sub(Duration::from_secs(4)).unwrap_or(SystemTime::UNIX_EPOCH);
    let future_time = now.checked_add(Duration::from_hours(1)).unwrap_or(SystemTime::UNIX_EPOCH);
    set_modified(&stale_lock, stale_time)?;
    set_modified(&future_lock, future_time)?;

    let stale_acquired = create(&stale, || Ok(now));
    let future_acquired = create(&future, || Ok(now));
    let metadata = opened_metadata(&free_lock);
    ensure_that(
      (
        fixture,
        free,
        [free_lock, stale_acquired, future_acquired],
        [stale_lock, future_lock],
        metadata,
      ),
      "a free lock can be acquired with an unavailable clock, and stale or future locks can be replaced",
      |observation| {
        let checked_free = &observation.1;
        let checked_locks = &observation.2;
        let checked_metadata = &observation.4;

        checked_free.exists()
          && checked_locks.iter().all(|lock| lock.as_ref().is_ok_and(Option::is_some))
          && checked_metadata.as_ref().is_some_and(StdResult::is_ok)
      },
    )
    .map(drop)
    .map_err(Into::into)
  }

  #[test]
  fn create_declines_uncreatable_lock_paths() -> TestResult<(TempDir, Acquisition)> {
    let fixture = TempDir::new("flock-missing")?;
    let missing_parent = fixture.child("missing").join("lock");

    let acquired = create(&missing_parent, sample_wall_time);
    ensure_that(
      (fixture, acquired),
      "file locking is skipped when its parent does not exist",
      |observation| {
        let checked_acquired = &observation.1;
        checked_acquired.as_ref().is_ok_and(Option::is_none)
      },
    )
    .map(drop)
    .map_err(Into::into)
  }

  #[test]
  fn clock_failure_preserves_existing_lockfile() -> TestResult<RejectedAcquisition> {
    let fixture = TempDir::new("flock-clock-failure")?;
    let path = fixture.child("held.lock");
    let contents = b"lock held by another builder";
    fs::write(&path, contents)?;

    let acquired = create(&path, unavailable_wall_time);
    let observed_contents = fs::read(&path);
    ensure_that(
      (fixture, path, acquired, observed_contents),
      "a failed sample retains the contended path, native error, and existing bytes",
      |observation| {
        matches!(
          observation.2,
          Err(TryBuildError::LockClock {
            path: ref contended_path,
            source: LockClockError::Sample(chrono::ClockError::Acquisition(ClockError::Unavailable)),
          }) if contended_path == &observation.1
        ) && observation.3.as_ref().is_ok_and(|observed| observed == contents)
      },
    )
    .map(drop)
    .map_err(Into::into)
  }

  #[test]
  fn retries_when_the_contended_lock_is_already_gone() -> TestResult<ContentionObservation> {
    ensure_that(
      change_expired_lockfile(|path| fs::remove_file(path))?,
      "successful owner release during eviction lets the waiter acquire a new lockfile",
      |observation| {
        observation.2.as_ref().is_some_and(StdResult::is_ok) && observation.3.as_ref().is_ok_and(Option::is_some) && observation.1.is_file()
      },
    )
    .map(drop)
    .map_err(Into::into)
  }

  #[test]
  fn falls_back_when_the_contended_lock_cannot_be_evicted() -> TestResult<ContentionObservation> {
    ensure_that(
      change_expired_lockfile(|path| {
        fs::remove_file(path)?;
        fs::create_dir_all(path)
      })?,
      "an unavailable file lock leaves the directory that replaced it in place",
      |observation| {
        observation.2.as_ref().is_some_and(StdResult::is_ok) && observation.3.as_ref().is_ok_and(Option::is_none) && observation.1.is_dir()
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

    let acquired = create(&path, sample_wall_time);
    let release_finished = release.join();
    let metadata = opened_metadata(&acquired);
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
          && checked_acquired.as_ref().is_ok_and(Option::is_some)
          && checked_metadata.as_ref().is_some_and(StdResult::is_ok)
      },
    )
    .map(drop)
    .map_err(Into::into)
  }

  #[test]
  fn poll_stops_when_signalled() -> TestResult<(TempDir, File, bool, MetadataObservation)> {
    let fixture = TempDir::new("flock-poll")?;
    let path = fixture.child("poll.lock");
    let lockfile = File::create(&path)?;
    let done = AtomicBool::new(true);
    let mut sampled = false;

    poll(
      &done,
      || {
        sampled = true;
        refresh_from_sample(&lockfile, sample_wall_time())
      },
      iter::once(()),
    );

    let metadata = fs::metadata(&path);
    ensure_that(
      (fixture, lockfile, sampled, metadata),
      "a signalled poll leaves the lockfile intact without reading the clock",
      |observation| {
        let checked_metadata = &observation.3;
        !observation.2 && checked_metadata.is_ok()
      },
    )
    .map(drop)
    .map_err(Into::into)
  }

  #[test]
  fn poll_refreshes_lockfile_after_a_failed_sample() -> TestResult<RefreshObservation> {
    let fixture = TempDir::new("flock-poll-refresh")?;
    let path = fixture.child("poll-refresh.lock");
    let lockfile = File::create(&path)?;
    let refresh_time = modified_time(&lockfile)?;
    let old_time = SystemTime::UNIX_EPOCH;
    set_modified(&lockfile, old_time)?;
    let mut samples = [unavailable_wall_time(), Ok(refresh_time)].into_iter();
    let mut timestamps = Vec::new();
    poll(
      &AtomicBool::new(false),
      || {
        timestamps.push(modified_time(&lockfile));
        refresh_from_sample(&lockfile, samples.next().unwrap_or_else(unavailable_wall_time))
      },
      iter::repeat_n((), 2),
    );

    let refreshed = modified_time(&lockfile);
    ensure_that(
      (fixture, lockfile, timestamps, refreshed, refresh_time),
      "a failed sample preserves the previous timestamp and the next tick refreshes it",
      |observation| {
        let preceding_timestamps = &observation.2;
        let final_timestamp = &observation.3;
        preceding_timestamps.len() == 2
          && preceding_timestamps
            .iter()
            .all(|timestamp| timestamp.as_ref().is_ok_and(|value| *value == old_time))
          && final_timestamp.as_ref().is_ok_and(|timestamp| *timestamp == observation.4)
      },
    )
    .map(drop)
    .map_err(Into::into)
  }

  #[test]
  fn poll_stops_when_timestamp_refresh_fails() -> StdResult<(), ComparisonFailure<u8, u8>> {
    let mut attempts = 0_u8;
    poll(
      &AtomicBool::new(false),
      || {
        attempts = attempts.saturating_add(1);
        Err(io::ErrorKind::PermissionDenied.into())
      },
      iter::repeat_n((), 2),
    );
    ensure_eq(attempts, 1, "a failed timestamp write stops the worker before its following tick").map(drop)
  }

  #[test]
  fn lock_replaces_the_expired_owner_refreshes_and_removes_the_file() -> TestResult<HeartbeatLifecycle> {
    let fixture = TempDir::new("flock-lifecycle")?;
    let path = fixture.child("held.lock");
    let mut expired = File::create(&path)?;
    expired.write_all(b"expired owner's bytes")?;
    set_modified(&expired, SystemTime::UNIX_EPOCH)?;
    drop(expired);

    let modified = || fs::metadata(&path).and_then(|metadata| metadata.modified());
    let observe_after_delay = |delay| {
      thread::sleep(delay);
      modified()
    };
    let acquired = acquire_observe_release(&path, || {
      let contents = fs::read(&path);
      let initial = modified();
      let refreshed = initial.as_ref().ok().and_then(|before| {
        iter::repeat_n(Duration::from_millis(100), 50)
          .map(observe_after_delay)
          .find(|observed| !observed.as_ref().is_ok_and(|after| after == before))
      });
      (contents, initial, refreshed)
    });
    let released = fs::metadata(&path);
    ensure_that(
      (fixture, acquired, released),
      "the acquired file replaces the expired owner's data, gets refreshed while held, and disappears after release",
      |observation| {
        observation
          .1
          .as_ref()
          .is_ok_and(|heartbeat| heartbeat.0.as_ref().is_ok_and(Vec::is_empty) && heartbeat.2.as_ref().is_some_and(StdResult::is_ok))
          && is_absent(&observation.2)
      },
    )
    .map(drop)
    .map_err(Into::into)
  }

  #[test]
  fn lock_acquire_falls_back_when_lockfile_is_unavailable() -> TestResult<LockLifecycle<1>> {
    let fixture = TempDir::new("flock-unavailable")?;
    let unavailable = fixture.child("missing").join("lock");

    let observed_acquisition = acquire_observe_release(&unavailable, || fs::metadata(&unavailable));
    let released = fs::metadata(&unavailable);
    ensure_that(
      (fixture, [observed_acquisition], released),
      "fallback acquisition and release leave the unavailable path untouched",
      |observation| {
        let acquisitions = &observation.1;
        acquisitions.iter().all(|acquisition| acquisition.as_ref().is_ok_and(is_absent)) && is_absent(&observation.2)
      },
    )
    .map(drop)
    .map_err(Into::into)
  }

  #[test]
  fn lock_can_be_reacquired_after_drop() -> TestResult<LockLifecycle<2>> {
    let fixture = TempDir::new("flock-reacquire")?;
    let path = fixture.child("reacquired.lock");
    let acquisitions = array::from_fn(|_| acquire_observe_release(&path, || fs::metadata(&path)));
    ensure_that(
      (fixture, acquisitions, fs::metadata(&path)),
      "both acquisitions hold the lockfile and the final release removes it",
      |observation| {
        observation
          .1
          .iter()
          .all(|acquisition| acquisition.as_ref().is_ok_and(StdResult::is_ok))
          && is_absent(&observation.2)
      },
    )
    .map(drop)
    .map_err(Into::into)
  }
}
