//! What kind of filesystem holds a file, and which I/O is safe there.

use std::fs::{File, Metadata};
use std::io;
use std::path::Path;
#[cfg(any(all(any(target_os = "linux", target_os = "android"), not(miri)), test))]
use std::sync::atomic::{AtomicU64, Ordering};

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
    /// [`Parallel`](Self::Parallel), but the client can lose a write that does
    /// not continue the last one, so a file is written from front to back.
    #[cfg_attr(not(any(target_os = "linux", target_os = "android")), allow(dead_code))]
    Ordered,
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
            Self::Ordered | Self::Network => RankedStore::Sequential,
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

/// The device of the last filesystem that was [`FsClass::Network`], or 0.
///
/// The client asks its server for every `fstatfs`, but not for the `fstat` of
/// a file that it has just opened.
/// The kernel can give the number to another filesystem after an unmount.
/// That one then counts as remote too, which is slower and safe.
#[cfg(all(any(target_os = "linux", target_os = "android"), not(miri)))]
static REMOTE: AtomicU64 = AtomicU64::new(0);

/// [`FsClass::Network`] for the device in `last`, else the answer of `ask`.
#[cfg(any(all(any(target_os = "linux", target_os = "android"), not(miri)), test))]
fn ask_once(
    last: &AtomicU64,
    device: impl Fn() -> Option<u64>,
    ask: impl FnOnce() -> FsClass,
) -> FsClass {
    let known = last.load(Ordering::Relaxed);
    if known != 0 && device() == Some(known) {
        return FsClass::Network;
    }
    let class = ask();
    if class == FsClass::Network
        && let Some(device) = device()
    {
        last.store(device, Ordering::Relaxed);
    }
    class
}

/// Whether `dir` is known to be [`FsClass::Network`] without a question to a
/// server. A `false` says nothing.
pub(crate) fn known_remote(dir: &Path) -> bool {
    #[cfg(test)]
    if let Some((class, _)) = FORCED.get() {
        return class == FsClass::Network;
    }
    #[cfg(all(any(target_os = "linux", target_os = "android"), not(miri)))]
    {
        use std::os::unix::fs::MetadataExt;
        let last = REMOTE.load(Ordering::Relaxed);
        last != 0 && std::fs::metadata(dir).is_ok_and(|meta| meta.dev() == last)
    }
    #[cfg(not(all(any(target_os = "linux", target_os = "android"), not(miri))))]
    {
        let _ = dir;
        false
    }
}

/// A failed query is [`FsClass::Network`], which assumes the least.
#[cfg(all(any(target_os = "linux", target_os = "android"), not(miri)))]
fn detect(file: &File, meta: Option<&Metadata>) -> FsClass {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::MetadataExt;
    let device = std::cell::LazyCell::new(|| match meta {
        Some(meta) => Some(meta.dev()),
        None => file.metadata().ok().map(|meta| meta.dev()),
    });
    let ask = || {
        let mut stat = unsafe { std::mem::zeroed::<libc::statfs>() };
        if unsafe { libc::fstatfs(file.as_raw_fd(), &mut stat) } != 0 {
            return FsClass::Network;
        }
        // Android has them signed.
        #[allow(clippy::unnecessary_cast)]
        let dev = || device.map(|dev| (libc::major(dev) as u32, libc::minor(dev) as u32));
        // The word is signed, and 32 bits wide on some targets.
        let magic = stat.f_type as u32;
        classify(magic, dev, |minor| {
            is_9p(file, minor, || std::fs::read("/proc/self/mountinfo"))
        })
    };
    ask_once(&REMOTE, || *device, ask)
}

/// Whether `file`, on the anonymous device `minor`, is of a 9p mount in the
/// mount `table`. Without a table the answer is yes, which assumes the least.
///
/// Each file that [`never_9p`] does not settle reads the table. The kernel
/// gives the device of an unmounted filesystem to the next mount, so an
/// answer that was kept could be about another one.
#[cfg(all(any(target_os = "linux", target_os = "android"), not(miri)))]
fn is_9p(file: &File, minor: u32, table: impl FnOnce() -> io::Result<Vec<u8>>) -> bool {
    !never_9p(file)
        && table().map_or(true, |table| {
            lists_9p(&String::from_utf8_lossy(&table), minor)
        })
}

/// Whether `file` answers a call that the 9p client does not have: the seals
/// of a tmpfs file, or the inode flags of btrfs, ZFS, bcachefs and overlayfs.
/// A `false` says nothing.
#[cfg(all(any(target_os = "linux", target_os = "android"), not(miri)))]
fn never_9p(file: &File) -> bool {
    use std::os::fd::AsRawFd;
    let fd = file.as_raw_fd();
    // The kernel stores an `int`, although the request names a `long`.
    let mut flags: libc::c_long = 0;
    // SAFETY: `flags` outlives the call, which stores nothing else.
    unsafe {
        libc::fcntl(fd, libc::F_GET_SEALS) >= 0
            || libc::ioctl(fd, libc::FS_IOC_GETFLAGS as _, &mut flags) == 0
    }
}

/// Whether `table`, in the format of `/proc/self/mountinfo`, has a 9p mount
/// on the anonymous device `minor`.
///
/// A line is `id parent major:minor root point options [tags] - type ...`.
/// A btrfs subvolume and a file of an overlay can have a device that no line
/// names. Every file of a 9p mount has the device of its line.
#[cfg(any(all(any(target_os = "linux", target_os = "android"), not(miri)), test))]
fn lists_9p(table: &str, minor: u32) -> bool {
    let device = format!("0:{minor}");
    table.lines().any(|line| {
        line.split_once(" - ").is_some_and(|(mount, filesystem)| {
            filesystem.starts_with("9p ") && mount.split(' ').nth(2) == Some(&device)
        })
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
    // The structure is 116 bytes, and the call wants 8-byte alignment. It
    // starts with its version and its size, 16 bits each.
    let mut info = [0u64; 15];
    info[0] = 116 << 16 | 2;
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
    settle_as(FsClass::of_file(file), file)
}

/// [`settle`] for a caller that knows the class of `file`.
pub(crate) fn settle_as(class: FsClass, file: &File) -> io::Result<()> {
    #[cfg(test)]
    if let Some((_, Some(errno))) = FORCED.get() {
        return Err(io::Error::from_raw_os_error(errno));
    }
    if class.maps() {
        return Ok(());
    }
    match file.sync_data() {
        // A pipe or a terminal cannot be synced, and nothing is stored there.
        Err(err)
            if matches!(
                err.kind(),
                io::ErrorKind::InvalidInput | io::ErrorKind::Unsupported
            ) && !file.metadata()?.is_file() =>
        {
            Ok(())
        }
        done => done,
    }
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
    retry_stale(is_stale, || {
        #[cfg(test)]
        read_fault()?;
        std::fs::read(path)
    })
}

/// Class of a Linux `statfs` magic.
///
/// An unknown filesystem is a network one, also on a block device, since
/// several nodes can mount one device.
/// A local disk that is not listed only loses its maps and waits for a sync,
/// while a cluster filesystem that counts as local can end in a SIGBUS.
/// A 9p client reports the magic of its server, so an anonymous device,
/// whose major number is 0, is checked for every magic.
#[cfg(any(all(any(target_os = "linux", target_os = "android"), not(miri)), test))]
fn classify(
    magic: u32,
    dev: impl FnOnce() -> Option<(u32, u32)>,
    is_9p: impl FnOnce(u32) -> bool,
) -> FsClass {
    let (class, needs_disk) = match magic {
        0x0102_1994 => (FsClass::Tmpfs, false),
        0x9123_683E     // btrfs
        | 0x794C_7630   // overlayfs
        | 0x2FC1_2FC1   // ZFS
        | 0xCA45_1A4E   // bcachefs
        | 0x8584_58F6   // ramfs
        | 0x2405_1905   // UBIFS
        | 0xE0F5_E1E2   // EROFS, also in an image file
            => (FsClass::Local, false),
        0x0000_EF53     // ext2, ext3, ext4
        | 0x5846_5342   // XFS
        | 0xF2F5_2010   // F2FS
        | 0x6573_5546   // FUSE, whose block device no other mount can share
        | 0x0000_4D44   // FAT
        | 0x2011_BAB0   // exFAT
        | 0x7366_746E   // NTFS
        | 0x5346_544E   // NTFS in the old driver
        | 0x0000_482B   // HFS+
        | 0x7371_7368   // SquashFS
        | 0x0000_9660   // ISO 9660
        | 0x1501_3346   // UDF
        | 0x3153_464A   // JFS
        | 0x5265_4973   // ReiserFS
        | 0x0000_3434   // NILFS2
            => (FsClass::Local, true),
        0x0BD0_0BD0     // Lustre
        | 0x4750_4653   // GPFS
        | 0x1983_0326   // BeeGFS
        | 0xAAD7_AAEA   // PanFS
        | 0x00C3_6400   // Ceph
        | 0x1803_1977   // WekaFS
        | 0x0116_1970   // GFS2
        | 0x7461_636F   // OCFS2
            => (FsClass::Parallel, false),
        0x2003_0528 => (FsClass::Ordered, false), // OrangeFS
        _ => return FsClass::Network,
    };
    match dev() {
        None => FsClass::Network,
        Some((0, minor)) if needs_disk || is_9p(minor) => FsClass::Network,
        Some(_) => class,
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
type Fault = Box<dyn FnMut() -> io::Result<()>>;

#[cfg(test)]
thread_local! {
    static FAULT: std::cell::RefCell<Option<Fault>> = const { std::cell::RefCell::new(None) };
}

/// The number of names in `dir`, without those of removed files.
///
/// An NFS client keeps such a file as `.nfs*` while it is open, and a child
/// process of another test can hold a copy of the handle.
#[cfg(test)]
pub(crate) fn count_names(dir: &Path) -> usize {
    let entries = std::fs::read_dir(dir).unwrap();
    entries
        .filter(|entry| {
            let name = entry.as_ref().unwrap().file_name();
            !name.as_encoded_bytes().starts_with(b".nfs")
        })
        .count()
}

/// Run `body` with `fault` called before each read of a file on this thread.
/// Its error is the one of the read.
#[cfg(test)]
pub(crate) fn faulty<T>(
    fault: impl FnMut() -> io::Result<()> + 'static,
    body: impl FnOnce() -> T,
) -> T {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            FAULT.take();
        }
    }
    let _reset = Reset;
    FAULT.set(Some(Box::new(fault)));
    body()
}

#[cfg(test)]
pub(crate) fn read_fault() -> io::Result<()> {
    FAULT.with_borrow_mut(|fault| fault.as_mut().map_or(Ok(()), |fault| fault()))
}

/// A fault that fails the read after `reads` good ones, once, with `kind`.
/// Another node publishes `text` at `path` just before.
#[cfg(test)]
pub(crate) fn replaced(
    path: &Path,
    text: &[u8],
    reads: usize,
    kind: io::ErrorKind,
) -> impl FnMut() -> io::Result<()> + 'static {
    let (path, text) = (path.to_owned(), text.to_owned());
    let mut left = reads as isize;
    move || {
        left -= 1;
        if left != -1 {
            return Ok(());
        }
        let new = path.with_extension("new");
        std::fs::write(&new, &text)?;
        std::fs::rename(&new, &path)?;
        Err(kind.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn anonymous(magic: u32) -> FsClass {
        classify(magic, || Some((0, 40)), |_| false)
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
            0x0116_1970,
            0x7461_636F,
        ] {
            assert_eq!(anonymous(magic), FsClass::Parallel, "{magic:#x}");
        }
        assert_eq!(anonymous(0x2003_0528), FsClass::Ordered);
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
            // Its directory can be on NFS, and it keeps old pages of a file
            // that another node writes.
            ("ecryptfs", 0xF15F),
            ("not yet invented", 0x1234_5678),
        ];
        for (name, magic) in remote {
            assert_eq!(anonymous(magic), FsClass::Network, "{name}");
        }
    }

    const MOUNTS: &str = "22 1 0:21 / / rw - btrfs /dev/sda rw\n\
        23 22 0:300 / /mnt/a\\040b rw shared:1 master:2 - 9p host rw,trans=virtio\n\
        24 22 0:30 / /9p rw - tmpfs 9p rw\n\
        25 22 8:44 / /disk rw - ext4 /dev/sda1 rw\n";

    #[test]
    fn a_9p_mount_is_remote_whatever_magic_its_server_has() {
        for magic in [
            0x0102_1994,
            0x9123_683E,
            0x794C_7630,
            0x2FC1_2FC1,
            0x0BD0_0BD0,
        ] {
            let on = |dev| classify(magic, || dev, |minor| lists_9p(MOUNTS, minor));
            let listed = anonymous(magic);
            assert_ne!(listed, FsClass::Network);
            assert_eq!(on(Some((0, 300))), FsClass::Network, "{magic:#x}");
            // The last is a btrfs subvolume, which no line names.
            for minor in [21, 30, 77] {
                assert_eq!(on(Some((0, minor))), listed, "{magic:#x} {minor}");
            }
            assert_eq!(on(None), FsClass::Network, "{magic:#x}");
        }
    }

    #[cfg(all(target_os = "linux", not(miri)))]
    #[test]
    fn a_device_of_the_mount_table_is_that_of_its_files() {
        use std::os::unix::fs::MetadataExt;
        let Ok(dev) = std::fs::metadata("/proc/self/").map(|meta| meta.dev()) else {
            return;
        };
        let table = std::fs::read_to_string("/proc/self/mountinfo").unwrap();
        assert_eq!(libc::major(dev), 0);
        assert!(!lists_9p(&table, libc::minor(dev)));
        assert!(lists_9p(
            &table.replace(" - proc ", " - 9p "),
            libc::minor(dev)
        ));
    }

    /// No file of `/proc` has seals or inode flags, and neither has one of 9p.
    #[cfg(all(target_os = "linux", not(miri)))]
    #[test]
    fn a_reused_device_is_looked_up_again() {
        use std::os::fd::FromRawFd;
        let file = File::open("/proc/self/status").unwrap();
        let on = |table: &str| is_9p(&file, 300, || Ok(table.into()));
        assert!(!on(&MOUNTS.replace(" - 9p ", " - ramfs ")));
        assert!(on(MOUNTS));
        assert!(is_9p(&file, 21, || Err(io::ErrorKind::NotFound.into())));
        // tmpfs is settled without a table.
        let fd = unsafe { libc::memfd_create(c"class".as_ptr(), 0) };
        assert!(fd >= 0);
        let file = unsafe { File::from_raw_fd(fd) };
        assert!(!is_9p(&file, 300, || unreachable!()));
    }

    #[test]
    fn only_a_known_filesystem_on_a_block_device_is_local() {
        let on_disk = |magic| classify(magic, || Some((8, 1)), |_| unreachable!());
        for magic in [0xEF53, 0x5846_5342, 0x6573_5546, 0xF2F5_2010, 0x9123_683E] {
            assert_eq!(on_disk(magic), FsClass::Local, "{magic:#x}");
        }
        for (name, magic) in [
            ("snfs", 0xBEEF_DEAD),
            ("acfs", 0x6163_6673),
            ("vxfs", 0xA501_FCF5),
            ("not yet invented", 0x1234_5678),
        ] {
            assert_eq!(on_disk(magic), FsClass::Network, "{name}");
        }
        assert_eq!(on_disk(0x0116_1970), FsClass::Parallel);
    }

    #[test]
    fn only_a_file_of_this_kernel_is_mapped_or_filled_by_each_rank() {
        let policy = |class: FsClass| (class.maps(), class.ranked_store());
        assert_eq!(policy(FsClass::Local), (true, RankedStore::Parallel));
        assert_eq!(policy(FsClass::Tmpfs), (true, RankedStore::Parallel));
        assert_eq!(policy(FsClass::Parallel), (false, RankedStore::MpiIo));
        assert_eq!(policy(FsClass::Ordered), (false, RankedStore::Sequential));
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

    #[cfg(all(target_os = "linux", not(miri)))]
    #[test]
    fn only_a_remote_file_is_synced() {
        use std::os::unix::fs::OpenOptionsExt;
        // This descriptor cannot be synced, so the error shows the call.
        let file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_PATH)
            .open(".")
            .unwrap();
        forced(FsClass::Local, None, || settle(&file)).unwrap();
        forced(FsClass::Network, None, || settle(&file)).unwrap_err();
        forced(FsClass::Parallel, None, || settle(&file)).unwrap_err();
    }

    #[cfg(unix)]
    #[test]
    fn a_pipe_is_written_without_a_sync() {
        let (_reader, writer) = io::pipe().unwrap();
        let pipe = File::from(std::os::fd::OwnedFd::from(writer));
        forced(FsClass::Network, None, || settle(&pipe)).unwrap();
    }

    #[test]
    fn a_remote_device_is_asked_about_once() {
        let last = AtomicU64::new(0);
        let class = |device, answer| {
            let mut asked = false;
            let class = ask_once(
                &last,
                || device,
                || {
                    asked = true;
                    answer
                },
            );
            (class, asked)
        };
        use FsClass::{Local, Network, Parallel};
        assert_eq!(class(Some(0), Local), (Local, true));
        assert_eq!(class(Some(7), Network), (Network, true));
        assert_eq!(class(Some(7), Local), (Network, false));
        // Only that answer is safe for a device number that is used again.
        for other in [Local, Parallel] {
            assert_eq!(class(Some(8), other), (other, true));
            assert_eq!(class(Some(8), other), (other, true));
        }
        assert_eq!(class(None, Network), (Network, true));
        assert_eq!(class(Some(7), Local), (Network, false));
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
