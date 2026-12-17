//! Observation of an actual ordinary eight-byte buffer copy. A witness is
//! not a certificate of a GPU producer or of every intervening guest write.
//! No copy, lifetime or signalling behaviour is changed by this diagnostic.
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

const MAX_RESOURCES: usize = 32768;
const MAX_WITNESSES: usize = 4096;
static LOST: AtomicBool = AtomicBool::new(false);
static ADMITTED: AtomicU64 = AtomicU64::new(0);
static PUBLISHED: AtomicU64 = AtomicU64::new(0);
static CONSUMED: AtomicU64 = AtomicU64::new(0);

fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_BVH_GUEST_OBSERVE").is_some_and(|v| v == "1"))
        && !LOST.load(Ordering::Acquire)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Resource {
    object: usize,
    generation: u64,
    start: usize,
    end: usize,
    committed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Endpoint {
    resource: Resource,
    address: usize,
}

impl Resource {
    fn endpoint(self, at: usize) -> Option<Endpoint> {
        (self.committed && self.start <= at && at.checked_add(8)? <= self.end).then_some(Endpoint {
            resource: self,
            address: at,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CopyWitness {
    pub copy: u64,
    pub source_object: usize,
    pub source_generation: u64,
    pub source: usize,
    pub destination_object: usize,
    pub destination_generation: u64,
    pub destination: usize,
    /// Value sampled after a confirmed whole copy, not a GPU producer proof.
    pub observed: u64,
}

#[derive(Clone, Copy)]
struct Published {
    source: Endpoint,
    destination: Endpoint,
    witness: CopyWitness,
}

#[derive(Default)]
struct Ledger {
    resources: BTreeMap<usize, Resource>,
    published: BTreeMap<usize, Published>,
    next: u64,
}

impl Ledger {
    fn next(&mut self) -> Option<u64> {
        self.next = self.next.checked_add(1)?;
        Some(self.next)
    }

    fn current(&self, endpoint: Endpoint) -> bool {
        self.resources.get(&endpoint.resource.object) == Some(&endpoint.resource)
            && endpoint.resource.committed
    }

    fn retire(&mut self, object: usize) {
        self.resources.remove(&object);
        self.published.retain(|_, p| {
            p.source.resource.object != object && p.destination.resource.object != object
        });
    }

    fn invalidate(&mut self, start: usize, end: usize) {
        self.published.retain(|_, p| {
            [p.source.address, p.destination.address]
                .iter()
                .all(|&a| a + 8 <= start || end <= a)
        });
    }
}

static LEDGER: OnceLock<Mutex<Ledger>> = OnceLock::new();

fn ledger<R>(f: impl FnOnce(&mut Ledger) -> Option<R>) -> Option<R> {
    if !enabled() {
        return None;
    }
    let Ok(mut l) = LEDGER
        .get_or_init(|| Mutex::new(Ledger::default()))
        .try_lock()
    else {
        LOST.store(true, Ordering::Release);
        return None;
    };
    let result = f(&mut l);
    if LOST.load(Ordering::Acquire) {
        None
    } else {
        result
    }
}

pub(crate) fn register_buffer(object: usize, start: usize, len: u64, committed: bool) {
    let _ = ledger(|l| {
        let end = usize::try_from(len).ok().and_then(|n| start.checked_add(n));
        let Some(end) = end.filter(|&end| start != 0 && start < end) else {
            return Some(());
        };
        if l.resources.len() >= MAX_RESOURCES || l.resources.contains_key(&object) {
            LOST.store(true, Ordering::Release);
            return None;
        }
        let Some(generation) = l.next() else {
            LOST.store(true, Ordering::Release);
            return None;
        };
        l.invalidate(start, end);
        // Even a transient overlapping resource invalidates an old token.
        // Do not re-admit the allocation after that alias is released.
        let mut exclusive = committed;
        for r in l.resources.values_mut() {
            if start < r.end && r.start < end {
                r.committed = false;
                exclusive = false;
            }
        }
        l.resources.insert(
            object,
            Resource {
                object,
                generation,
                start,
                end,
                committed: exclusive,
            },
        );
        Some(())
    });
}

pub(crate) fn retire_buffer(object: usize) {
    let _ = ledger(|l| {
        l.retire(object);
        Some(())
    });
}

pub(crate) struct CopyObservation {
    id: u64,
    source: Endpoint,
    destination: Endpoint,
    used: AtomicBool,
}

/// The call has resolved both actual resource ranges. A placed/address
/// buffer is not an allocation identity; only owned committed memory qualifies.
pub(crate) fn observe_copy(
    dst_object: usize,
    dst: usize,
    src_object: usize,
    src: usize,
    len: usize,
) -> Option<CopyObservation> {
    if len == 0 || !enabled() {
        return None;
    }
    ledger(|l| {
        // A later requested write revokes a previous witness. It does not
        // itself publish one.
        l.invalidate(dst, dst.checked_add(len)?);
        if len != 8 || src == dst {
            return None;
        }
        let source = l.resources.get(&src_object)?.endpoint(src)?;
        let destination = l.resources.get(&dst_object)?.endpoint(dst)?;
        if source.resource == destination.resource || !l.current(source) || !l.current(destination)
        {
            return None;
        }
        let id = l.next()?;
        ADMITTED.fetch_add(1, Ordering::Relaxed);
        Some(CopyObservation {
            id,
            source,
            destination,
            used: AtomicBool::new(false),
        })
    })
}

impl CopyObservation {
    /// Called only at the ordinary CPU copy step, before its actual copy.
    /// A joined, taken, remapped or repeated recording is not admitted.
    pub(crate) fn begin(&self, dst: usize, src: usize, len: usize) -> Option<u64> {
        if !enabled() {
            return None;
        }
        let repeated = self.used.swap(true, Ordering::AcqRel);
        ledger(|l| {
            l.published.remove(&self.destination.address);
            if repeated
                || len != 8
                || src != self.source.address
                || dst != self.destination.address
                || !l.current(self.source)
                || !l.current(self.destination)
            {
                return None;
            }
            Some(crate::watch::changes())
        })
    }

    /// Called after the existing copy's whole-success path only. Read the
    /// destination without materializing memory; it is an observed value,
    /// not an assertion that no other writer could have run.
    pub(crate) fn finish(&self, mapping: u64) {
        if !enabled() || mapping != crate::watch::changes() {
            return;
        }
        let mut observed = 0u64;
        let mut copied = 0usize;
        // SAFETY: the kernel checks the source and writes into a local qword.
        // No registry lock spans the kernel call. Release/reuse during the
        // read is rejected by the subsequent generation check.
        let ok = unsafe {
            windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory(
                windows_sys::Win32::System::Threading::GetCurrentProcess(),
                self.destination.address as *const _,
                (&raw mut observed).cast(),
                8,
                &mut copied,
            )
        };
        if ok == 0 || copied != 8 {
            return;
        }
        let _ = ledger(|l| {
            if mapping != crate::watch::changes()
                || !l.current(self.source)
                || !l.current(self.destination)
            {
                return None;
            }
            if l.published.len() >= MAX_WITNESSES {
                LOST.store(true, Ordering::Release);
                return None;
            }
            l.published.insert(
                self.destination.address,
                Published {
                    source: self.source,
                    destination: self.destination,
                    witness: CopyWitness {
                        copy: self.id,
                        source_object: self.source.resource.object,
                        source_generation: self.source.resource.generation,
                        source: self.source.address,
                        destination_object: self.destination.resource.object,
                        destination_generation: self.destination.resource.generation,
                        destination: self.destination.address,
                        observed,
                    },
                },
            );
            PUBLISHED.fetch_add(1, Ordering::Relaxed);
            Some(())
        });
    }

    pub(crate) fn refuse(&self) {
        self.used.store(true, Ordering::Release);
        let _ = ledger(|l| {
            l.published.remove(&self.destination.address);
            Some(())
        });
    }
}

/// Join to a semantic getter's actual resource, mapped address and returned
/// value. Consume once; neither a stale address nor equal bytes alone suffice.
pub fn take_copy_witness(resource: usize, address: usize, value: u64) -> Option<CopyWitness> {
    let witness = ledger(|l| {
        let p = l.published.remove(&address)?;
        (p.destination.resource.object == resource
            && p.witness.observed == value
            && l.current(p.source)
            && l.current(p.destination))
        .then_some(p.witness)
    });
    if witness.is_some() {
        CONSUMED.fetch_add(1, Ordering::Relaxed);
    }
    witness
}

pub fn copy_witness_status() -> (u64, u64, u64, bool) {
    (
        ADMITTED.load(Ordering::Relaxed),
        PUBLISHED.load(Ordering::Relaxed),
        CONSUMED.load(Ordering::Relaxed),
        LOST.load(Ordering::Acquire),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn actual_ordinary_copy_witness() {
        const CHILD: &str = "VICTORY_RT_WITNESS_TEST_CHILD";
        if std::env::var_os(CHILD).is_none() {
            // Isolate the read-once switch and global resource registry.
            let mut child = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "rt::publication::tests::actual_ordinary_copy_witness",
                    "--nocapture",
                ])
                .env(CHILD, "1")
                .env("VICTORY_BVH_GUEST_OBSERVE", "1")
                .stdout(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
            loop {
                if child.try_wait().unwrap().is_some() {
                    break;
                }
                if std::time::Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    panic!("ordinary copy witness child timed out");
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            let output = child.wait_with_output().unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stdout)
            );
            assert!(String::from_utf8_lossy(&output.stdout).contains("RT_COPY_WITNESS_OK"));
            return;
        }
        let source = Box::new(0x1234_5678_9abc_def0u64);
        let mut destination = Box::new(0u64);
        let src = (&raw const *source) as usize;
        let dst = (&raw mut *destination) as usize;
        register_buffer(1, src, 8, true);
        register_buffer(2, dst, 8, true);
        let copy = observe_copy(2, dst, 1, src, 8).unwrap();
        assert!(take_copy_witness(2, dst, *source).is_none());
        let mapping = copy.begin(dst, src, 8).unwrap();
        assert!(crate::host::copy_mapped(
            dst as *mut u8,
            src as *const u8,
            8,
            true
        ));
        copy.finish(mapping);
        let witness = take_copy_witness(2, dst, *source).unwrap();
        assert_eq!(*destination, *source);
        assert_eq!(witness.source, src);
        assert_eq!(witness.destination, dst);
        assert!(take_copy_witness(2, dst, *source).is_none());
        assert!(copy.begin(dst, src, 8).is_none());

        let stale = observe_copy(2, dst, 1, src, 8).unwrap();
        retire_buffer(2);
        register_buffer(2, dst, 8, true);
        assert!(stale.begin(dst, src, 8).is_none());
        let aliased = observe_copy(2, dst, 1, src, 8).unwrap();
        register_buffer(3, dst, 8, false);
        retire_buffer(3);
        assert!(aliased.begin(dst, src, 8).is_none());
        assert!(observe_copy(2, dst, 1, src, 8).is_none());
        println!("RT_COPY_WITNESS_OK");
    }
}
