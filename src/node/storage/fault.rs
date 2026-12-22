//! Test-only faults. Prefix writes go to real files and use Write::write_all's
//! actual short-write handling. Sync errors occur before issuing the syscall.
use std::{
    cell::Cell,
    fs::File,
    io::{self, Write},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Site {
    Body,
    BodySync,
    SegmentDir,
    Repair,
    SiblingRead,
    RepairSync,
    SegmentHeader,
    SegmentSlot,
    SwapRename,
    SwapCleanup,
    VersionRename,
    VersionDir,
    Prune,
    Frame,
    Payload,
    JournalSync,
    Head,
    HeadSync,
    HeadRename,
    GuardDir,
    TrimJournal,
    TrimJournalSync,
    TrimSegment,
    TrimSegmentSync,
    RemoveRetired,
    Packed,
    PackedSync,
    PackedRename,
    PackedDir,
    Snapshot,
    SnapshotSync,
    SnapshotDir,
    SnapshotPublish,
}

#[derive(Clone, Copy, Debug)]
pub(super) enum Fault {
    Full,
    Io,
    Short,
    Torn,
    Zero,
}

thread_local! {
    static ARMED: Cell<Option<(Site, Fault, usize)>> = const {Cell::new(None)};
}

pub(super) fn inject<T>(site: Site, fault: Fault, skip: usize, run: impl FnOnce() -> T) -> T {
    assert!(ARMED.replace(Some((site, fault, skip))).is_none());
    let result = run();
    assert!(ARMED.take().is_none(), "missed {site:?} {fault:?}");
    result
}

fn take(site: Site) -> Option<Fault> {
    let (target, fault, skip) = ARMED.get()?;
    if target != site {
        return None;
    }
    if skip > 0 {
        ARMED.set(Some((target, fault, skip - 1)));
        return None;
    }
    ARMED.set(None);
    Some(fault)
}

fn error(fault: Fault) -> io::Error {
    io::Error::from_raw_os_error(match fault {
        Fault::Full | Fault::Torn => libc::ENOSPC,
        Fault::Io => libc::EIO,
        _ => panic!("write fault used on non-write operation"),
    })
}

pub(super) fn check(site: Site) -> io::Result<()> {
    match take(site) {
        None => Ok(()),
        Some(fault) => Err(error(fault)),
    }
}

struct Writer<'a> {
    file: &'a File,
    fault: Option<Fault>,
}

impl Write for Writer<'_> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        match self.fault.take() {
            None => self.file.write(data),
            Some(Fault::Zero) => Ok(0),
            Some(fault @ (Fault::Torn | Fault::Short)) => {
                assert!(data.len() >= 2);
                if matches!(fault, Fault::Torn) {
                    self.fault = Some(Fault::Full);
                }
                self.file.write(&data[..data.len() / 2])
            }
            Some(fault) => Err(error(fault)),
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

pub(super) fn write(site: Site, file: &mut File, data: &[u8]) -> io::Result<()> {
    Writer {
        file,
        fault: take(site),
    }
    .write_all(data)
}
