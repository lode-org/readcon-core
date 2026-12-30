//! What kind of filesystem holds a file, and which I/O is safe there.

use std::fs::{File, Metadata};
use std::io;
use std::path::Path;

#[cfg(any(feature = "mpi", test))]
use crate::writer::RankedStore;

/// Filesystems that need the same treatment share a class.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum FsClass {
    /// This kernel owns every page, so files are mapped and errors are immediate.
    Local,
    /// [`Local`](Self::Local) without a disk behind it.
    Tmpfs,
    /// Shared by many nodes that may write disjoint ranges of one file together.
    #[cfg_attr(not(any(target_os = "linux", target_os = "android")), allow(dead_code))]
    Parallel,
    /// Shared by many nodes whose caches agree only when a file is closed.
    Network,
}

impl FsClass {
    /// Whether a file may be mapped.
    ///
    /// On a shared filesystem another node can shorten the file, and a page
    /// that cannot be fetched is a SIGBUS instead of an error.
    pub(crate) fn maps(self) -> bool {
        matches!(self, Self::Local | Self::Tmpfs)
    }

    /// How the ranks of one job fill a file.
    ///
    /// Disjoint writes from several nodes to one NFS or SMB file can lose
    /// each other's pages, so only rank 0 writes there.
    #[cfg(any(feature = "mpi", test))]
    pub(crate) fn ranked_store(self) -> RankedStore {
        match self {
            Self::Local | Self::Tmpfs => RankedStore::Parallel,
            Self::Parallel => RankedStore::MpiIo,
            Self::Network => RankedStore::Sequential,
        }
    }

    /// Class of an open file or directory.
    pub(crate) fn of_file(file: &File) -> Self {
        Self::of_known(file, None)
    }

    /// [`of_file`](Self::of_file) for a caller that may hold the metadata of `file`.
    pub(crate) fn of_known(file: &File, meta: Option<&Metadata>) -> Self {
        #[cfg(test)]
        if let Some((class, _)) = FORCED.get() {
            return class;
        }
        detect(file, meta)
    }

    /// Class of the directory `path` will be created in.
    #[cfg(feature = "mpi")]
    pub(crate) fn of_destination(path: &Path) -> Self {
        nearest_dir(path).map_or(Self::Network, |dir| Self::of_file(&dir))
    }
}

/// The nearest ancestor of `path` that exists, since the rest will be made inside it.
///
/// A directory that cannot be opened is an error: the one above may be on
/// another filesystem.
#[cfg(feature = "mpi")]
fn nearest_dir(path: &Path) -> io::Result<File> {
    let mut open = std::fs::OpenOptions::new();
    open.read(true);
    // A directory that allows writes and not reads can still be named.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut open, libc::O_PATH | libc::O_DIRECTORY);
    let path = Path::new(".").join(path);
    let mut found = Err(io::ErrorKind::NotFound.into());
    for dir in path.ancestors().skip(1) {
        found = open.open(dir);
        if !matches!(&found, Err(err) if err.kind() == io::ErrorKind::NotFound) {
            break;
        }
    }
    found
}

/// A failed query is [`FsClass::Network`], which assumes the least.
#[cfg(all(any(target_os = "linux", target_os = "android"), not(miri)))]
fn detect(file: &File, meta: Option<&Metadata>) -> FsClass {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::MetadataExt;
    let mut stat = unsafe { std::mem::zeroed::<libc::statfs>() };
    if unsafe { libc::fstatfs(file.as_raw_fd(), &mut stat) } != 0 {
        return FsClass::Network;
    }
    // The word is signed, and 32 bits wide on some targets.
    classify(stat.f_type as u32, || {
        let dev = match meta {
            Some(meta) => Ok(meta.dev()),
            None => file.metadata().map(|meta| meta.dev()),
        };
        dev.is_ok_and(|dev| libc::major(dev) != 0)
    })
}

#[cfg(all(any(target_vendor = "apple", target_os = "freebsd"), not(miri)))]
fn detect(file: &File, _: Option<&Metadata>) -> FsClass {
    use std::os::fd::AsRawFd;
    let mut stat = unsafe { std::mem::zeroed::<libc::statfs>() };
    let known = unsafe { libc::fstatfs(file.as_raw_fd(), &mut stat) } == 0;
    if known && stat.f_flags as u64 & libc::MNT_LOCAL as u64 != 0 {
        FsClass::Local
    } else {
        FsClass::Network
    }
}

/// Windows describes the protocol of a file only when it has one. A share
/// answers through any path to it, and `ERROR_INVALID_PARAMETER` is the answer
/// for a file of this system.
#[cfg(all(windows, not(miri)))]
fn detect(file: &File, _: Option<&Metadata>) -> FsClass {
    use std::ffi::c_void;
    use std::os::windows::io::AsRawHandle;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetFileInformationByHandleEx(
            file: *mut c_void,
            class: i32,
            info: *mut c_void,
            size: u32,
        ) -> i32;
    }
    const FILE_REMOTE_PROTOCOL_INFO: i32 = 13;
    const ERROR_INVALID_PARAMETER: i32 = 87;
    // The first version is 116 bytes, and the call wants 8-byte alignment.
    let mut info = [0u64; 15];
    let (ptr, size) = (info.as_mut_ptr().cast(), size_of_val(&info) as u32);
    let handle = file.as_raw_handle();
    let remote =
        unsafe { GetFileInformationByHandleEx(handle, FILE_REMOTE_PROTOCOL_INFO, ptr, size) } != 0;
    let refused = io::Error::last_os_error().raw_os_error();
    if !remote && refused == Some(ERROR_INVALID_PARAMETER) {
        FsClass::Local
    } else {
        FsClass::Network
    }
}

/// Miri cannot map a file, and no other system is known here.
#[cfg(any(
    miri,
    not(any(
        target_os = "linux",
        target_os = "android",
        target_vendor = "apple",
        target_os = "freebsd",
        windows
    ))
))]
fn detect(_: &File, _: Option<&Metadata>) -> FsClass {
    FsClass::Network
}

/// Report a failed store before the file is given its final name.
///
/// A shared filesystem accepts bytes into a cache and learns later that the
/// quota is spent or the server is gone, so the bytes are sent now.
/// A local disk has already reserved the space.
pub(crate) fn settle(file: &File) -> io::Result<()> {
    #[cfg(test)]
    if let Some((_, Some(errno))) = FORCED.get() {
        return Err(io::Error::from_raw_os_error(errno));
    }
    if FsClass::of_file(file).maps() {
        return Ok(());
    }
    file.sync_data()
}

/// Run `read`, which opens a path, again when its error is `stale`.
///
/// ESTALE means that another node published a new file at the path after the
/// open, so the next open finds that one.
pub(crate) fn retry_stale<T, E>(
    stale: impl Fn(&E) -> bool,
    mut read: impl FnMut() -> Result<T, E>,
) -> Result<T, E> {
    for _ in 0..2 {
        match read() {
            Err(err) if stale(&err) => {}
            done => return done,
        }
    }
    read()
}

pub(crate) fn is_stale(err: &io::Error) -> bool {
    err.kind() == io::ErrorKind::StaleNetworkFileHandle
}

/// [`std::fs::read`] of the file now at `path`.
pub(crate) fn read_file(path: &Path) -> io::Result<Vec<u8>> {
    retry_stale(is_stale, || std::fs::read(path))
}

/// Class of a Linux `statfs` magic.
///
/// Only two groups need a name: parallel filesystems, and local ones without
/// a block device.
/// Any other filesystem without a block device is a network client (NFS, SMB,
/// AFS) or a FUSE daemon that may be one.
/// The device is asked for ext4 and XFS too, because a 9p client reports the
/// magic of its server.
#[cfg(any(all(any(target_os = "linux", target_os = "android"), not(miri)), test))]
fn classify(magic: u32, on_block_device: impl FnOnce() -> bool) -> FsClass {
    match magic {
        0x0102_1994 => FsClass::Tmpfs,
        0x9123_683E     // btrfs
        | 0x794C_7630   // overlayfs
        | 0x2FC1_2FC1   // ZFS
        | 0xCA45_1A4E   // bcachefs
        | 0x8584_58F6   // ramfs
        | 0x0000_F15F   // eCryptfs
        | 0x2405_1905   // UBIFS
        | 0xE0F5_E1E2   // EROFS in an image file
        => FsClass::Local,
        0x0BD0_0BD0     // Lustre
        | 0x4750_4653   // GPFS
        | 0x1983_0326   // BeeGFS
        | 0xAAD7_AAEA   // PanFS
        | 0x2003_0528   // OrangeFS
        | 0x00C3_6400   // Ceph
        | 0x1803_1977   // WekaFS
        | 0x0116_1970   // GFS2
        | 0x7461_636F   // OCFS2
        => FsClass::Parallel,
        _ if on_block_device() => FsClass::Local,
        _ => FsClass::Network,
    }
}

#[cfg(test)]
thread_local! {
    static FORCED: std::cell::Cell<Option<(FsClass, Option<i32>)>> =
        const { std::cell::Cell::new(None) };
}

/// Run `body` as if every file were of `class`. With `late_error`, every
/// [`settle`] on this thread fails with that errno.
#[cfg(test)]
pub(crate) fn forced<T>(class: FsClass, late_error: Option<i32>, body: impl FnOnce() -> T) -> T {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            FORCED.set(None);
        }
    }
    let _reset = Reset;
    FORCED.set(Some((class, late_error)));
    body()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn anonymous(magic: u32) -> FsClass {
        classify(magic, || false)
    }

    /// The magics are those of `linux/magic.h`, coreutils `stat`, and ROMIO.
    #[test]
    fn a_magic_without_a_block_device_is_remote_unless_it_is_listed() {
        for magic in [0x9123_683E, 0x794C_7630, 0x2FC1_2FC1, 0xE0F5_E1E2] {
            assert_eq!(anonymous(magic), FsClass::Local, "{magic:#x}");
        }
        for magic in [
            0x0BD0_0BD0,
            0x4750_4653,
            0x1983_0326,
            0xAAD7_AAEA,
            0x2003_0528,
            0x0116_1970,
            0x7461_636F,
        ] {
            assert_eq!(anonymous(magic), FsClass::Parallel, "{magic:#x}");
        }
        let remote = [
            ("nfs", 0x6969),
            ("cifs", 0xFF53_4D42),
            ("smb2", 0xFE53_4D42),
            ("smb", 0x517B),
            ("9p", 0x0102_1997),
            ("9p of an ext4 server", 0xEF53),
            ("9p of an XFS server", 0x5846_5342),
            ("afs", 0x5346_414F),
            ("kafs", 0x6B41_4653),
            ("coda", 0x7375_7245),
            ("ncp", 0x564C),
            ("vboxsf", 0x786F_4256),
            ("vmhgfs", 0xBACB_ACBC),
            ("fuse", 0x6573_5546),
            ("daos", 0xDA05_AD10),
            ("not yet invented", 0x1234_5678),
        ];
        for (name, magic) in remote {
            assert_eq!(anonymous(magic), FsClass::Network, "{name}");
        }
    }

    #[test]
    fn an_unlisted_magic_on_a_block_device_is_local() {
        for magic in [0xEF53, 0x5846_5342, 0x6573_5546, 0xF2F5_2010] {
            assert_eq!(classify(magic, || true), FsClass::Local, "{magic:#x}");
        }
    }

    #[test]
    fn only_a_file_of_this_kernel_is_mapped_or_filled_by_each_rank() {
        let policy = |class: FsClass| (class.maps(), class.ranked_store());
        assert_eq!(policy(FsClass::Local), (true, RankedStore::Parallel));
        assert_eq!(policy(FsClass::Tmpfs), (true, RankedStore::Parallel));
        assert_eq!(policy(FsClass::Parallel), (false, RankedStore::MpiIo));
        assert_eq!(policy(FsClass::Network), (false, RankedStore::Sequential));
    }

    #[cfg(all(target_os = "linux", not(miri)))]
    #[test]
    fn a_file_in_memory_is_tmpfs_and_a_pipe_is_never_mapped() {
        use std::os::fd::{FromRawFd, OwnedFd};
        let fd = unsafe { libc::memfd_create(c"class".as_ptr(), 0) };
        assert!(fd >= 0);
        assert_eq!(
            FsClass::of_file(&unsafe { File::from_raw_fd(fd) }),
            FsClass::Tmpfs
        );
        let (reader, _writer) = std::io::pipe().unwrap();
        assert!(!FsClass::of_file(&File::from(OwnedFd::from(reader))).maps());
    }

    /// `\\localhost\C$` is a share of this machine.
    #[cfg(windows)]
    #[test]
    fn a_file_of_a_share_is_remote_and_a_local_one_is_not() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("file");
        std::fs::write(&path, b"").unwrap();
        assert_eq!(
            FsClass::of_file(&File::open(&path).unwrap()),
            FsClass::Local
        );
        let share = format!(r"\\localhost\{}", path.display()).replacen(':', "$", 1);
        // The share needs an administrator.
        if let Ok(file) = File::open(share) {
            assert_eq!(FsClass::of_file(&file), FsClass::Network);
        }
    }

    #[cfg(feature = "mpi")]
    #[test]
    fn a_missing_directory_takes_the_class_of_the_one_above() {
        let dir = tempfile::tempdir().unwrap();
        for class in [FsClass::Local, FsClass::Parallel] {
            forced(class, None, || {
                let deep = dir.path().join("not/made/yet.con");
                assert_eq!(FsClass::of_destination(&deep), class);
                assert_eq!(FsClass::of_destination(Path::new("bare.con")), class);
            });
        }
    }

    /// The directory above may be on another filesystem.
    #[cfg(feature = "mpi")]
    #[test]
    fn a_directory_that_cannot_be_read_does_not_take_the_class_above() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let root = tempfile::tempdir().unwrap();
        let drop_box = root.path().join("drop");
        std::fs::create_dir(&drop_box).unwrap();
        let mode = |mode| {
            let mode = std::fs::Permissions::from_mode(mode);
            std::fs::set_permissions(&drop_box, mode).unwrap();
        };
        mode(0o333);
        let found = nearest_dir(&drop_box.join("out.con")).and_then(|dir| dir.metadata());
        mode(0o755);
        #[cfg(target_os = "linux")]
        assert_eq!(
            found.unwrap().ino(),
            std::fs::metadata(&drop_box).unwrap().ino()
        );
        #[cfg(not(target_os = "linux"))]
        assert_ne!(
            found.map_or(0, |dir| dir.ino()),
            std::fs::metadata(root.path()).unwrap().ino()
        );
        // A file in the place of a directory is an error too.
        let file = root.path().join("file");
        std::fs::write(&file, b"").unwrap();
        forced(FsClass::Local, None, || {
            let below = FsClass::of_destination(&file.join("sub/out.con"));
            assert_eq!(below, FsClass::Network);
        });
    }

    #[cfg(unix)]
    #[test]
    fn only_a_remote_file_is_synced() {
        // A pipe cannot be synced, so the error shows the call.
        let (_reader, writer) = io::pipe().unwrap();
        let pipe = File::from(std::os::fd::OwnedFd::from(writer));
        forced(FsClass::Local, None, || settle(&pipe)).unwrap();
        forced(FsClass::Network, None, || settle(&pipe)).unwrap_err();
        forced(FsClass::Parallel, None, || settle(&pipe)).unwrap_err();
    }

    #[test]
    fn a_stale_read_is_tried_again_and_other_errors_are_not() {
        let run = |failures: usize, kind: io::ErrorKind| {
            let mut calls = 0;
            let read = retry_stale(is_stale, || {
                calls += 1;
                if calls <= failures {
                    Err(io::Error::from(kind))
                } else {
                    Ok(())
                }
            });
            (read.is_ok(), calls)
        };
        let stale = io::ErrorKind::StaleNetworkFileHandle;
        assert_eq!(run(2, stale), (true, 3));
        assert_eq!(run(9, stale), (false, 3));
        assert_eq!(run(1, io::ErrorKind::NotFound), (false, 1));
    }
}
