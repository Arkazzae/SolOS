//! Bounded guest filesystem, independent of the host filesystem.
//!
//! Volumes are emulated FATX partitions, not a FATX disk-image formatter:
//! Partition1 (E:) exists from the start with an explicit capacity, and a
//! game cache partition (3..5, X/Y/Z) gets an empty volume when the title
//! formats it. Each volume keeps its own allocation-unit quota. Allocation units are
//! 16 KiB (32 sectors of 512 bytes); directories consume at least one unit,
//! including bounded accounting for 64-byte entries and an end marker.
//! Files may reserve units beyond EOF. Closing a handle does
//! not delete its node. No host path, file descriptor or NAS write exists here.
//!
//! Xbox ABI constants: nxdk lib/xboxkrnl/xboxkrnl.h (CC0). Guest structure
//! parsing and numeric kernel HANDLE allocation belong to the kernel bridge.

use std::collections::BTreeMap;

mod save;
pub use save::MAX_SAVE_BYTES;

pub const SYNCHRONIZE: u32 = 0x0010_0000;
pub const DELETE: u32 = 0x0001_0000;
pub const GENERIC_READ: u32 = 0x8000_0000;
pub const GENERIC_WRITE: u32 = 0x4000_0000;
pub const GENERIC_EXECUTE: u32 = 0x2000_0000;
pub const GENERIC_ALL: u32 = 0x1000_0000;
pub const FILE_READ_DATA: u32 = 1;
pub const FILE_LIST_DIRECTORY: u32 = 1;
pub const FILE_WRITE_DATA: u32 = 2;
pub const FILE_ADD_FILE: u32 = 2;
pub const FILE_APPEND_DATA: u32 = 4;
pub const FILE_ADD_SUBDIRECTORY: u32 = 4;
pub const FILE_EXECUTE: u32 = 0x20;
pub const FILE_READ_ATTRIBUTES: u32 = 0x80;
pub const FILE_WRITE_ATTRIBUTES: u32 = 0x100;
pub const FILE_SHARE_READ: u32 = 1;
pub const FILE_SHARE_WRITE: u32 = 2;
pub const FILE_SHARE_DELETE: u32 = 4;
pub const FILE_DIRECTORY_FILE: u32 = 1;
pub const FILE_WRITE_THROUGH: u32 = 2;
pub const FILE_SEQUENTIAL_ONLY: u32 = 4;
pub const FILE_SYNCHRONOUS_IO_ALERT: u32 = 0x10;
pub const FILE_SYNCHRONOUS_IO_NONALERT: u32 = 0x20;
pub const FILE_NON_DIRECTORY_FILE: u32 = 0x40;
pub const FILE_RANDOM_ACCESS: u32 = 0x800;
pub const FILE_OPEN_FOR_BACKUP_INTENT: u32 = 0x4000;
pub const FILE_OPEN_FOR_FREE_SPACE_QUERY: u32 = 0x0080_0000;
pub const FILE_OPENED: u32 = 1;
pub const FILE_CREATED: u32 = 2;
pub const FILE_OVERWRITTEN: u32 = 3;
pub const FILE_SUPERSEDED: u32 = 0;
pub const FILE_ATTRIBUTE_READONLY: u32 = 1;
pub const FILE_ATTRIBUTE_HIDDEN: u32 = 2;
pub const FILE_ATTRIBUTE_SYSTEM: u32 = 4;
pub const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
pub const FILE_ATTRIBUTE_ARCHIVE: u32 = 0x20;
/// The FAT attribute bits a file can be created with and keeps (FATX stores
/// them in one byte); DIRECTORY comes from the node's type.
const KEPT_ATTRIBUTES: u32 = FILE_ATTRIBUTE_READONLY
    | FILE_ATTRIBUTE_HIDDEN
    | FILE_ATTRIBUTE_SYSTEM
    | FILE_ATTRIBUTE_ARCHIVE;
pub const FILE_ATTRIBUTE_NORMAL: u32 = 0x80;
const HDD_PREFIX: &[u8] = b"\\Device\\Harddisk0\\Partition";
/// Partition1, the title's E: data volume.
pub const DATA_PARTITION: u8 = 1;
const DOS_PREFIX: &[u8] = b"\\??\\";
const SYNC_OPTIONS: u32 = FILE_SYNCHRONOUS_IO_ALERT | FILE_SYNCHRONOUS_IO_NONALERT;
const ALLOCATION_BYTES: u64 = 16 * 1024;
const DATA_PAGE_BYTES: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
pub struct NodeId(u32);
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
pub struct FileId(u32);

impl FileId {
    /// A placeholder root that stands for a directory on the DVD: such
    /// opens are resolved by the kernel and never reach GuestFs.
    pub const DISC: Self = Self(u32::MAX);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Root {
    Namespace,
    DosDevices,
    Directory(FileId),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Disposition {
    Supersede,
    Open,
    Create,
    OpenIf,
    Overwrite,
    OverwriteIf,
}

impl TryFrom<u32> for Disposition {
    type Error = FsError;
    fn try_from(value: u32) -> Result<Self, FsError> {
        match value {
            0 => Ok(Self::Supersede),
            1 => Ok(Self::Open),
            2 => Ok(Self::Create),
            3 => Ok(Self::OpenIf),
            4 => Ok(Self::Overwrite),
            5 => Ok(Self::OverwriteIf),
            _ => Err(FsError::InvalidParameter),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct OpenRequest<'a> {
    pub root: Root,
    /// Already parsed counted ANSI bytes, without a terminating NUL.
    pub path: &'a [u8],
    pub case_insensitive: bool,
    pub desired_access: u32,
    pub share_access: u32,
    pub options: u32,
    pub disposition: Disposition,
    /// Supported creation attributes: NORMAL alone, or any of READONLY, HIDDEN,
    /// SYSTEM and ARCHIVE (see [`attributes_supported`]). DIRECTORY is derived
    /// from FILE_DIRECTORY_FILE, never used to silently change a node's type.
    pub file_attributes: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Opened {
    pub id: FileId,
    pub node: NodeId,
    /// IoStatusBlock.Information for this open/create operation.
    pub information: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct VolumeProfile {
    pub allocation_units: u64,
    pub bytes_per_sector: u32,
    pub sectors_per_allocation_unit: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Limits {
    pub max_nodes: usize,
    pub max_open_files: usize,
    pub max_links: usize,
    pub max_path_bytes: usize,
    pub max_component_bytes: usize,
    pub max_io_bytes: usize,
    pub max_file_bytes: usize,
    /// Upper bound on the explicit volume profile, including directory units.
    /// Reject larger profiles rather than advertise space we cannot provide.
    pub max_volume_bytes: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_nodes: 4096,
            max_open_files: 256,
            max_links: 32,
            max_path_bytes: 4096,
            max_component_bytes: 42,
            max_io_bytes: 1024 * 1024,
            max_file_bytes: 64 * 1024 * 1024,
            max_volume_bytes: 64 * 1024 * 1024,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VolumeSize {
    pub total_allocation_units: u64,
    pub available_allocation_units: u64,
    pub sectors_per_allocation_unit: u32,
    pub bytes_per_sector: u32,
}

impl VolumeSize {
    /// Xbox FILE_FS_SIZE_INFORMATION (class 3), exactly 24 bytes.
    pub fn to_le_bytes(self) -> [u8; 24] {
        let mut bytes = [0; 24];
        bytes[..8].copy_from_slice(&self.total_allocation_units.to_le_bytes());
        bytes[8..16].copy_from_slice(&self.available_allocation_units.to_le_bytes());
        bytes[16..20].copy_from_slice(&self.sectors_per_allocation_unit.to_le_bytes());
        bytes[20..24].copy_from_slice(&self.bytes_per_sector.to_le_bytes());
        bytes
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NodeKind {
    Directory,
    File,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileInfo {
    pub node: NodeId,
    pub kind: NodeKind,
    pub end_of_file: u64,
    pub allocation_size: u64,
    pub position: u64,
    pub granted_access: u32,
    pub options: u32,
    pub attributes: u32,
    pub creation_time: u64,
    pub last_access_time: u64,
    pub last_write_time: u64,
    pub change_time: u64,
}

impl FileInfo {
    /// Xbox FileNetworkOpenInformation (class 34). nxdk xboxkrnl.h specifies
    /// four times, allocation size, EOF and attributes; the ABI size is 56.
    /// Guest serialization is independent of host u64 alignment or endianness.
    pub fn network_open_information(self) -> [u8; 56] {
        let mut bytes = [0; 56];
        for (index, value) in [
            self.creation_time,
            self.last_access_time,
            self.last_write_time,
            self.change_time,
            self.allocation_size,
            self.end_of_file,
        ]
        .into_iter()
        .enumerate()
        {
            bytes[index * 8..index * 8 + 8].copy_from_slice(&value.to_le_bytes());
        }
        bytes[48..52].copy_from_slice(&self.attributes.to_le_bytes());
        bytes
    }
}

/// One entry of a directory listing, as NtQueryDirectoryFile reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirectoryEntry {
    pub name: Vec<u8>,
    pub kind: NodeKind,
    pub end_of_file: u64,
    pub allocation_size: u64,
    pub attributes: u32,
    pub creation_time: u64,
    pub last_access_time: u64,
    pub last_write_time: u64,
    pub change_time: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FsError {
    InvalidParameter,
    InvalidName,
    PathSyntax,
    NameNotFound,
    PathNotFound,
    NameCollision,
    NotDirectory,
    IsDirectory,
    InvalidHandle,
    AccessDenied,
    SharingViolation,
    DiskFull,
    EndOfFile,
    LimitExceeded,
    NotSupported,
    LinkLoop,
    /// A partition that holds no FATX volume yet (an unformatted cache).
    UnrecognizedVolume,
}

impl FsError {
    pub fn status(self) -> u32 {
        match self {
            Self::InvalidParameter => 0xc000_000d,
            Self::InvalidName => 0xc000_0033,
            Self::PathSyntax => 0xc000_003b,
            Self::NameNotFound => 0xc000_0034,
            Self::PathNotFound => 0xc000_003a,
            Self::NameCollision => 0xc000_0035,
            Self::NotDirectory => 0xc000_0103,
            Self::IsDirectory => 0xc000_00ba,
            Self::InvalidHandle => 0xc000_0008,
            Self::AccessDenied => 0xc000_0022,
            Self::SharingViolation => 0xc000_0043,
            Self::DiskFull => 0xc000_007f,
            Self::EndOfFile => 0xc000_0011,
            Self::LimitExceeded => 0xc000_009a,
            Self::NotSupported => 0xc000_00bb,
            Self::LinkLoop => 0xc000_003b,
            Self::UnrecognizedVolume => 0xc000_014f,
        }
    }
}
impl std::fmt::Display for FsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "guest filesystem {self:?} ({:#010x})", self.status())
    }
}
impl std::error::Error for FsError {}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
enum Content {
    Directory(BTreeMap<Vec<u8>, NodeId>),
    File(FileData),
}
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
struct FileData {
    units: u64,
    length: u64,
    #[serde(with = "crate::snapshot::pages")]
    pages: BTreeMap<u64, Box<[u8; DATA_PAGE_BYTES]>>,
}
impl FileData {
    fn read(&self, mut offset: u64, mut output: &mut [u8]) {
        while !output.is_empty() {
            let page = offset / DATA_PAGE_BYTES as u64;
            let within = (offset % DATA_PAGE_BYTES as u64) as usize;
            let count = output.len().min(DATA_PAGE_BYTES - within);
            if let Some(data) = self.pages.get(&page) {
                output[..count].copy_from_slice(&data[within..within + count]);
            } else {
                output[..count].fill(0);
            }
            offset += count as u64;
            output = &mut output[count..];
        }
    }
    fn write(&mut self, mut offset: u64, mut input: &[u8]) {
        while !input.is_empty() {
            let page = offset / DATA_PAGE_BYTES as u64;
            let within = (offset % DATA_PAGE_BYTES as u64) as usize;
            let count = input.len().min(DATA_PAGE_BYTES - within);
            self.pages
                .entry(page)
                .or_insert_with(|| Box::new([0; DATA_PAGE_BYTES]))[within..within + count]
                .copy_from_slice(&input[..count]);
            offset += count as u64;
            input = &input[count..];
        }
        self.length = self.length.max(offset);
    }
}
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct Node {
    name: Vec<u8>,
    /// The partition whose volume holds this node.
    volume: u8,
    content: Content,
    attributes: u32,
    creation_time: u64,
    last_access_time: u64,
    last_write_time: u64,
    change_time: u64,
}
impl Node {
    fn new(name: Vec<u8>, volume: u8, content: Content, attributes: u32, time: u64) -> Self {
        Self {
            name,
            volume,
            content,
            attributes,
            creation_time: time,
            last_access_time: time,
            last_write_time: time,
            change_time: time,
        }
    }
    fn units(&self) -> u64 {
        match &self.content {
            Content::Directory(children) => directory_units(children.len()),
            Content::File(data) => data.units,
        }
    }
    fn kind(&self) -> NodeKind {
        match self.content {
            Content::Directory(_) => NodeKind::Directory,
            Content::File(_) => NodeKind::File,
        }
    }
}
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct OpenFile {
    node: NodeId,
    access: u32,
    share: u32,
    options: u32,
    position: u64,
}

#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
struct Volume {
    root: NodeId,
    profile: VolumeProfile,
    allocated_units: u64,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct GuestFs {
    volumes: BTreeMap<u8, Volume>,
    limits: Limits,
    nodes: BTreeMap<NodeId, Node>,
    files: BTreeMap<FileId, OpenFile>,
    /// DOS drive aliases map to counted guest namespace paths, never host paths.
    links: BTreeMap<Vec<u8>, Vec<u8>>,
    next_node: u32,
    next_file: u32,
    /// Explicit virtual FILETIME clock. It starts at the coldboot epoch zero;
    /// callers may synchronize/set it, including intentional backward changes.
    system_time: u64,
}

impl GuestFs {
    pub fn new(profile: VolumeProfile, limits: Limits) -> Result<Self, FsError> {
        if profile.bytes_per_sector != 512 || profile.sectors_per_allocation_unit != 32 {
            return Err(FsError::NotSupported);
        }
        if profile.allocation_units.saturating_mul(ALLOCATION_BYTES) > limits.max_volume_bytes {
            return Err(FsError::LimitExceeded);
        }
        if profile
            .allocation_units
            .checked_mul(ALLOCATION_BYTES)
            .is_none()
            || limits.max_nodes < 3
            || limits.max_open_files == 0
            || limits.max_path_bytes == 0
            || limits.max_component_bytes < 5
            || limits.max_io_bytes == 0
            || limits.max_file_bytes == 0
        {
            return Err(FsError::InvalidParameter);
        }
        if profile.allocation_units < 3 {
            return Err(FsError::DiskFull);
        }
        let mut nodes = BTreeMap::new();
        let mut children = BTreeMap::new();
        for (index, name) in [b"TDATA".as_slice(), b"UDATA".as_slice()]
            .into_iter()
            .enumerate()
        {
            let id = NodeId(index as u32 + 2);
            children.insert(fold(name), id);
            nodes.insert(
                id,
                Node::new(
                    name.to_vec(),
                    DATA_PARTITION,
                    Content::Directory(BTreeMap::new()),
                    FILE_ATTRIBUTE_DIRECTORY,
                    0,
                ),
            );
        }
        nodes.insert(
            NodeId(1),
            Node::new(
                Vec::new(),
                DATA_PARTITION,
                Content::Directory(children),
                FILE_ATTRIBUTE_DIRECTORY,
                0,
            ),
        );
        let data = Volume {
            root: NodeId(1),
            profile,
            allocated_units: 3,
        };
        Ok(Self {
            volumes: BTreeMap::from([(DATA_PARTITION, data)]),
            limits,
            nodes,
            files: BTreeMap::new(),
            links: BTreeMap::new(),
            next_node: 4,
            next_file: 1,
            system_time: 0,
        })
    }

    /// Gives a game cache partition (3..5) a new, empty volume, as the
    /// title's format of it leaves: only the root directory. Any previous
    /// volume there is discarded; open files on it refuse the format.
    pub fn format_volume(&mut self, partition: u8, profile: VolumeProfile) -> Result<(), FsError> {
        if !(3..=5).contains(&partition) {
            return Err(FsError::InvalidParameter);
        }
        if profile.bytes_per_sector != 512 || profile.sectors_per_allocation_unit != 32 {
            return Err(FsError::NotSupported);
        }
        if profile.allocation_units == 0 {
            return Err(FsError::DiskFull);
        }
        if self
            .files
            .values()
            .any(|file| self.nodes[&file.node].volume == partition)
        {
            return Err(FsError::SharingViolation);
        }
        let others = self
            .nodes
            .values()
            .filter(|node| node.volume != partition)
            .count();
        if others + 1 > self.limits.max_nodes || self.next_node == u32::MAX {
            return Err(FsError::LimitExceeded);
        }
        self.nodes.retain(|_, node| node.volume != partition);
        let root = NodeId(self.next_node);
        self.next_node += 1;
        self.nodes.insert(
            root,
            Node::new(
                Vec::new(),
                partition,
                Content::Directory(BTreeMap::new()),
                FILE_ATTRIBUTE_DIRECTORY,
                self.system_time,
            ),
        );
        self.volumes.insert(
            partition,
            Volume {
                root,
                profile,
                allocated_units: 1,
            },
        );
        Ok(())
    }

    pub fn has_volume(&self, partition: u8) -> bool {
        self.volumes.contains_key(&partition)
    }

    /// Whether any handle is open on a node of this partition's volume.
    pub fn volume_in_use(&self, partition: u8) -> bool {
        self.files
            .values()
            .any(|file| self.nodes[&file.node].volume == partition)
    }

    fn volume(&self, node: NodeId) -> &Volume {
        &self.volumes[&self.nodes[&node].volume]
    }

    fn charge(&mut self, node: NodeId, units: i64) {
        let partition = self.nodes[&node].volume;
        let volume = self.volumes.get_mut(&partition).unwrap();
        volume.allocated_units = volume.allocated_units.wrapping_add_signed(units);
    }

    /// Supply the guest's logical system clock, in 100 ns FILETIME ticks.
    /// No host time is read, and no metadata is modified merely by setting it.
    pub fn set_system_time(&mut self, time: u64) {
        self.system_time = time;
    }

    pub fn open_count(&self) -> usize {
        self.files.len()
    }
    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }
    pub fn max_io_bytes(&self) -> usize {
        self.limits.max_io_bytes
    }
    /// Resident file-page payload only, excluding BTreeMap/metadata overhead.
    /// Sparse holes consume guest quota without allocating host payload pages.
    pub fn resident_data_bytes(&self) -> usize {
        self.nodes
            .values()
            .map(|node| match &node.content {
                Content::File(data) => data.pages.len() * DATA_PAGE_BYTES,
                Content::Directory(_) => 0,
            })
            .sum()
    }

    pub fn open(&mut self, request: OpenRequest<'_>) -> Result<Opened, FsError> {
        if !attributes_supported(request.file_attributes) {
            return Err(FsError::NotSupported);
        }
        let access = expand_access(request.desired_access)?;
        validate_options(request.options, access)?;
        if request.share_access & !7 != 0 {
            return Err(FsError::InvalidParameter);
        }
        if self.files.len() >= self.limits.max_open_files || self.next_file == u32::MAX {
            return Err(FsError::LimitExceeded);
        }
        let (start, components, trailing_separator) =
            self.resolve_path(request.root, request.path)?;
        let (parent, existing, name) = self.walk(start, &components, request.case_insensitive)?;
        let create_directory = request.options & FILE_DIRECTORY_FILE != 0;
        let (node, information) = if let Some(id) = existing {
            let node = &self.nodes[&id];
            let directory = node.kind() == NodeKind::Directory;
            if create_directory && !directory {
                return Err(FsError::NotDirectory);
            }
            if (request.options & FILE_NON_DIRECTORY_FILE != 0
                || matches!(
                    request.disposition,
                    Disposition::Overwrite | Disposition::OverwriteIf | Disposition::Supersede
                ))
                && directory
            {
                return Err(FsError::IsDirectory);
            }
            if trailing_separator && !directory {
                return Err(FsError::NotDirectory);
            }
            if request.disposition == Disposition::Create {
                return Err(FsError::NameCollision);
            }
            // A read-only file cannot be opened to write, delete or replace; the
            // file system says so before it looks at who else has it open.
            if !directory
                && node.attributes & FILE_ATTRIBUTE_READONLY != 0
                && (access & (FILE_WRITE_DATA | FILE_APPEND_DATA | DELETE) != 0
                    || matches!(
                        request.disposition,
                        Disposition::Overwrite | Disposition::OverwriteIf | Disposition::Supersede
                    ))
            {
                return Err(FsError::AccessDenied);
            }
            self.check_sharing(id, access, request.share_access)?;
            if matches!(
                request.disposition,
                Disposition::Overwrite | Disposition::OverwriteIf | Disposition::Supersede
            ) {
                let required = if request.disposition == Disposition::Supersede {
                    DELETE
                } else {
                    FILE_WRITE_DATA
                };
                if access & required == 0 {
                    return Err(FsError::AccessDenied);
                }
                if request.disposition == Disposition::Supersede
                    && self.files.values().any(|file| file.node == id)
                {
                    // Replacing a name while retaining an old open object
                    // needs detached-node lifetime accounting. Do not rewrite
                    // the other handle's object as if it were the new file.
                    return Err(FsError::NotSupported);
                }
                let units = node.units();
                self.charge(id, -(units as i64));
                let node = self.nodes.get_mut(&id).unwrap();
                node.content = Content::File(FileData::default());
                let new_attributes = request.file_attributes & KEPT_ATTRIBUTES;
                if request.disposition == Disposition::Supersede {
                    // Supersede replaces metadata; overwrite preserves existing
                    // attributes and ORs requested flags (ZwCreateFile remarks).
                    node.attributes = file_attributes(new_attributes, false);
                    node.creation_time = self.system_time;
                    node.last_access_time = self.system_time;
                } else {
                    node.attributes = file_attributes(node.attributes | new_attributes, false);
                }
                node.last_write_time = self.system_time;
                node.change_time = self.system_time;
                (
                    id,
                    if request.disposition == Disposition::Supersede {
                        FILE_SUPERSEDED
                    } else {
                        FILE_OVERWRITTEN
                    },
                )
            } else {
                (id, FILE_OPENED)
            }
        } else {
            if matches!(
                request.disposition,
                Disposition::Open | Disposition::Overwrite
            ) {
                return Err(FsError::NameNotFound);
            }
            if trailing_separator && !create_directory {
                return Err(FsError::NotDirectory);
            }
            if self.nodes.len() >= self.limits.max_nodes || self.next_node == u32::MAX {
                return Err(FsError::LimitExceeded);
            }
            if create_directory
                && !matches!(
                    request.disposition,
                    Disposition::Create | Disposition::OpenIf
                )
            {
                return Err(FsError::InvalidParameter);
            }
            let children = match &self.nodes[&parent].content {
                Content::Directory(children) => children,
                _ => return Err(FsError::NotDirectory),
            };
            let key = fold(&name);
            // FATX names cannot coexist merely by varying ASCII case, even
            // when the caller requested case-sensitive lookup.
            if children.contains_key(&key) {
                return Err(FsError::NameCollision);
            }
            let extra = directory_units(children.len() + 1) - directory_units(children.len())
                + u64::from(create_directory);
            self.check_space(parent, extra)?;
            let volume = self.nodes[&parent].volume;
            let id = NodeId(self.next_node);
            let content = if create_directory {
                Content::Directory(BTreeMap::new())
            } else {
                Content::File(FileData::default())
            };
            let attributes = file_attributes(request.file_attributes, create_directory);
            self.nodes.insert(
                id,
                Node::new(name, volume, content, attributes, self.system_time),
            );
            let parent_node = self.nodes.get_mut(&parent).unwrap();
            let Content::Directory(children) = &mut parent_node.content else {
                unreachable!()
            };
            children.insert(key, id);
            parent_node.last_write_time = self.system_time;
            parent_node.change_time = self.system_time;
            self.next_node += 1;
            self.charge(parent, extra as i64);
            (id, FILE_CREATED)
        };
        let id = FileId(self.next_file);
        self.files.insert(
            id,
            OpenFile {
                node,
                access,
                share: request.share_access,
                options: request.options,
                position: 0,
            },
        );
        self.next_file += 1;
        Ok(Opened {
            id,
            node,
            information,
        })
    }

    pub fn close(&mut self, id: FileId) -> Result<(), FsError> {
        self.files
            .remove(&id)
            .map(|_| ())
            .ok_or(FsError::InvalidHandle)
    }

    pub fn query_size(&self, id: FileId) -> Result<VolumeSize, FsError> {
        let volume = self.volume(self.file(id)?.node);
        Ok(VolumeSize {
            total_allocation_units: volume.profile.allocation_units,
            available_allocation_units: volume.profile.allocation_units - volume.allocated_units,
            sectors_per_allocation_unit: volume.profile.sectors_per_allocation_unit,
            bytes_per_sector: volume.profile.bytes_per_sector,
        })
    }

    pub fn info(&self, id: FileId) -> Result<FileInfo, FsError> {
        let file = self.file(id)?;
        let node = &self.nodes[&file.node];
        Ok(FileInfo {
            node: file.node,
            kind: node.kind(),
            end_of_file: match &node.content {
                Content::File(data) => data.length,
                _ => 0,
            },
            allocation_size: node.units() * ALLOCATION_BYTES,
            position: file.position,
            granted_access: file.access,
            options: file.options,
            attributes: node.attributes,
            creation_time: node.creation_time,
            last_access_time: node.last_access_time,
            last_write_time: node.last_write_time,
            change_time: node.change_time,
        })
    }

    /// The entries of an open directory in the order they were created, which
    /// is the order FATX keeps them in on the disk; neither `.` nor `..` is
    /// listed. Reading a directory needs the handle's read (list) access.
    pub fn list_directory(&self, id: FileId) -> Result<Vec<DirectoryEntry>, FsError> {
        let file = self.file(id)?;
        let Content::Directory(children) = &self.nodes[&file.node].content else {
            return Err(FsError::NotDirectory);
        };
        if file.access & FILE_READ_DATA == 0 {
            return Err(FsError::AccessDenied);
        }
        let mut ids: Vec<NodeId> = children.values().copied().collect();
        ids.sort_unstable();
        Ok(ids
            .into_iter()
            .map(|id| {
                let node = &self.nodes[&id];
                DirectoryEntry {
                    name: node.name.clone(),
                    kind: node.kind(),
                    end_of_file: match &node.content {
                        Content::File(data) => data.length,
                        _ => 0,
                    },
                    allocation_size: node.units() * ALLOCATION_BYTES,
                    attributes: node.attributes,
                    creation_time: node.creation_time,
                    last_access_time: node.last_access_time,
                    last_write_time: node.last_write_time,
                    change_time: node.change_time,
                }
            })
            .collect())
    }

    /// Immediate I/O only. Kernel event/APC completion is outside this API.
    pub fn read(
        &mut self,
        id: FileId,
        offset: Option<u64>,
        buffer: &mut [u8],
    ) -> Result<usize, FsError> {
        let file = self.file(id)?;
        if file.access & FILE_READ_DATA == 0 {
            return Err(FsError::AccessDenied);
        }
        let Content::File(data) = &self.nodes[&file.node].content else {
            return Err(FsError::IsDirectory);
        };
        if buffer.len() > self.limits.max_io_bytes {
            return Err(FsError::LimitExceeded);
        }
        let position = io_position(file, offset)?;
        let length = if buffer.is_empty() {
            0
        } else {
            if position >= data.length {
                return Err(FsError::EndOfFile);
            }
            buffer.len().min((data.length - position) as usize)
        };
        if length != 0 {
            data.read(position, &mut buffer[..length]);
        }
        let node = file.node;
        if file.options & SYNC_OPTIONS != 0 {
            self.files.get_mut(&id).unwrap().position = position + length as u64;
        }
        if length != 0 {
            self.nodes.get_mut(&node).unwrap().last_access_time = self.system_time;
        }
        Ok(length)
    }

    pub fn write(
        &mut self,
        id: FileId,
        offset: Option<u64>,
        data: &[u8],
    ) -> Result<usize, FsError> {
        let file = self.file(id)?;
        if file.access & (FILE_WRITE_DATA | FILE_APPEND_DATA) == 0 {
            return Err(FsError::AccessDenied);
        }
        let Content::File(content) = &self.nodes[&file.node].content else {
            return Err(FsError::IsDirectory);
        };
        if data.len() > self.limits.max_io_bytes {
            return Err(FsError::LimitExceeded);
        }
        let position = if file.access & FILE_WRITE_DATA == 0 {
            content.length
        } else {
            io_position(file, offset)?
        };
        if data.is_empty() {
            return Ok(0);
        }
        let end = position
            .checked_add(data.len() as u64)
            .ok_or(FsError::InvalidParameter)?;
        if end > self.limits.max_file_bytes as u64 {
            return Err(FsError::LimitExceeded);
        }
        let length = content.length.max(end);
        let extra = file_units(length).saturating_sub(content.units);
        let node = file.node;
        self.check_space(node, extra)?;
        let synchronous = file.options & SYNC_OPTIONS != 0;
        let Content::File(content) = &mut self.nodes.get_mut(&node).unwrap().content else {
            unreachable!()
        };
        content.write(position, data);
        content.units += extra;
        let node = self.nodes.get_mut(&node).unwrap();
        node.last_write_time = self.system_time;
        node.change_time = self.system_time;
        let node = file_node(&self.files, id);
        self.charge(node, extra as i64);
        if synchronous {
            self.files.get_mut(&id).unwrap().position = end;
        }
        Ok(data.len())
    }

    /// Stores a real DOS-name mapping. A target may be unavailable yet;
    /// subsequent resolution still reports the missing path/device.
    pub fn create_symbolic_link(&mut self, name: &[u8], target: &[u8]) -> Result<(), FsError> {
        let key = drive_name(name)?;
        self.validate_path(target)?;
        if !target.starts_with(b"\\") {
            return Err(FsError::PathSyntax);
        }
        if self.links.contains_key(&key) {
            return Err(FsError::NameCollision);
        }
        if self.links.len() >= self.limits.max_links {
            return Err(FsError::LimitExceeded);
        }
        self.links.insert(key, target.to_vec());
        Ok(())
    }
    /// The absolute namespace path a name refers to after following DOS drive
    /// links: how a device outside GuestFs (the DVD) is reached through `D:`.
    pub fn expand_links(&self, root: Root, path: &[u8]) -> Result<Vec<u8>, FsError> {
        self.validate_path(path)?;
        let mut absolute = match root {
            Root::Namespace if path.starts_with(b"\\") => path.to_vec(),
            Root::Namespace => return Err(FsError::PathSyntax),
            Root::DosDevices => {
                let mut prefixed = DOS_PREFIX.to_vec();
                prefixed.extend_from_slice(path.strip_prefix(DOS_PREFIX).unwrap_or(path));
                prefixed
            }
            Root::Directory(_) => return Err(FsError::InvalidParameter),
        };
        for _ in 0..8 {
            let Some(rest) = absolute.strip_prefix(DOS_PREFIX) else {
                return Ok(absolute);
            };
            if rest.len() < 2 || rest[1] != b':' || (rest.len() > 2 && rest[2] != b'\\') {
                return Err(FsError::PathSyntax);
            }
            let target = self
                .links
                .get(&drive_name(&rest[..2])?)
                .ok_or(FsError::PathNotFound)?;
            let mut next = target.clone();
            let suffix = &rest[2..];
            if next.last() == Some(&b'\\') && suffix.first() == Some(&b'\\') {
                next.pop();
            }
            next.extend_from_slice(suffix);
            self.validate_path(&next)?;
            absolute = next;
        }
        Err(FsError::LinkLoop)
    }

    /// FileEndOfFileInformation changes the node shared by all open handles.
    /// Growth is sparse. Shrinking also clears the tail of the last retained
    /// page so growing the same file again cannot expose the discarded data.
    pub fn set_end_of_file(&mut self, id: FileId, length: u64) -> Result<(), FsError> {
        self.resize_file(id, length, false)
    }

    /// FileAllocationInformation may reserve clusters beyond EOF. Reducing
    /// the allocation below EOF truncates the file to the requested byte.
    pub fn set_allocation(&mut self, id: FileId, bytes: u64) -> Result<(), FsError> {
        self.resize_file(id, bytes, true)
    }

    fn resize_file(&mut self, id: FileId, bytes: u64, allocation: bool) -> Result<(), FsError> {
        let file = self.file(id)?;
        if file.access & FILE_WRITE_DATA == 0 {
            return Err(FsError::AccessDenied);
        }
        let node = file.node;
        let Content::File(data) = &self.nodes[&node].content else {
            return Err(FsError::IsDirectory);
        };
        if bytes > self.limits.max_file_bytes as u64 {
            return Err(FsError::LimitExceeded);
        }
        let length = if allocation { bytes.min(data.length) } else { bytes };
        let units = if allocation || length < data.length {
            file_units(bytes)
        } else {
            data.units.max(file_units(bytes))
        };
        let delta = units as i64 - data.units as i64;
        if delta > 0 {
            self.check_space(node, delta as u64)?;
        }
        let entry = self.nodes.get_mut(&node).unwrap();
        let Content::File(data) = &mut entry.content else {
            unreachable!()
        };
        if length < data.length {
            let page = length / DATA_PAGE_BYTES as u64;
            let tail = (length % DATA_PAGE_BYTES as u64) as usize;
            data.pages.split_off(&(page + u64::from(tail != 0)));
            if tail != 0 && let Some(bytes) = data.pages.get_mut(&page) {
                bytes[tail..].fill(0);
            }
        }
        data.units = units;
        data.length = length;
        entry.last_write_time = self.system_time;
        entry.change_time = self.system_time;
        self.charge(node, delta);
        Ok(())
    }

    /// FilePositionInformation: the handle's current byte offset.
    pub fn set_position(&mut self, id: FileId, position: u64) -> Result<(), FsError> {
        let file = self.files.get_mut(&id).ok_or(FsError::InvalidHandle)?;
        file.position = position;
        Ok(())
    }

    /// The target of a DOS drive link, `D:` or `\\??\\D:`.
    pub fn symbolic_link_target(&self, name: &[u8]) -> Result<&[u8], FsError> {
        self.links
            .get(&drive_name(name)?)
            .map(Vec::as_slice)
            .ok_or(FsError::NameNotFound)
    }

    pub fn delete_symbolic_link(&mut self, name: &[u8]) -> Result<(), FsError> {
        self.links
            .remove(&drive_name(name)?)
            .map(|_| ())
            .ok_or(FsError::NameNotFound)
    }

    fn file(&self, id: FileId) -> Result<&OpenFile, FsError> {
        self.files.get(&id).ok_or(FsError::InvalidHandle)
    }
    fn check_space(&self, node: NodeId, additional: u64) -> Result<(), FsError> {
        let volume = self.volume(node);
        if additional > volume.profile.allocation_units - volume.allocated_units {
            Err(FsError::DiskFull)
        } else {
            Ok(())
        }
    }
    fn check_sharing(&self, node: NodeId, access: u32, share: u32) -> Result<(), FsError> {
        for other in self.files.values().filter(|file| file.node == node) {
            if share_classes(access) & !other.share != 0
                || share_classes(other.access) & !share != 0
            {
                return Err(FsError::SharingViolation);
            }
        }
        Ok(())
    }
    fn validate_path(&self, path: &[u8]) -> Result<(), FsError> {
        if path.len() > self.limits.max_path_bytes {
            return Err(FsError::LimitExceeded);
        }
        if path.contains(&0) || path.contains(&b'/') {
            return Err(FsError::InvalidName);
        }
        Ok(())
    }
    fn resolve_path(
        &self,
        root: Root,
        path: &[u8],
    ) -> Result<(NodeId, Vec<Vec<u8>>, bool), FsError> {
        self.validate_path(path)?;
        let trailing = path.last() == Some(&b'\\');
        let (start, mut absolute) = match root {
            Root::Directory(id) => {
                let file = self.file(id)?;
                if self.nodes[&file.node].kind() != NodeKind::Directory {
                    return Err(FsError::NotDirectory);
                }
                if path.starts_with(b"\\") {
                    return Err(FsError::PathSyntax);
                }
                (file.node, path.to_vec())
            }
            Root::Namespace => {
                if !path.starts_with(b"\\") {
                    return Err(FsError::PathSyntax);
                }
                (NodeId(1), path.to_vec())
            }
            Root::DosDevices => {
                let mut prefixed = DOS_PREFIX.to_vec();
                prefixed.extend_from_slice(path.strip_prefix(DOS_PREFIX).unwrap_or(path));
                (NodeId(1), prefixed)
            }
        };
        if matches!(root, Root::Directory(_)) {
            return Ok((start, self.components(&absolute)?, trailing));
        }
        let _ = start;
        for _ in 0..8 {
            if let Some((partition, rest)) = partition_path(&absolute) {
                let volume =
                    self.volumes
                        .get(&partition)
                        .ok_or(if (1..=5).contains(&partition) {
                            FsError::UnrecognizedVolume
                        } else {
                            FsError::PathNotFound
                        })?;
                return Ok((volume.root, self.components(rest)?, trailing));
            }
            let Some(rest) = absolute.strip_prefix(DOS_PREFIX) else {
                return Err(FsError::PathNotFound);
            };
            if rest.len() < 2 || rest[1] != b':' || (rest.len() > 2 && rest[2] != b'\\') {
                return Err(FsError::PathSyntax);
            }
            let key = drive_name(&rest[..2])?;
            let target = self.links.get(&key).ok_or(FsError::PathNotFound)?;
            let mut next = target.clone();
            let suffix = &rest[2..];
            if next.last() == Some(&b'\\') && suffix.first() == Some(&b'\\') {
                next.pop();
            }
            next.extend_from_slice(suffix);
            self.validate_path(&next)?;
            absolute = next;
        }
        Err(FsError::LinkLoop)
    }
    fn validate_component(&self, name: &[u8]) -> Result<(), FsError> {
        if name.is_empty()
            || name.len() > self.limits.max_component_bytes
            || name == b"."
            || name == b".."
            || name.iter().any(|byte| {
                matches!(byte, b'\\' | b':' | b'*' | b'?' | b'"' | b'<' | b'>' | b'|')
            })
        {
            return Err(FsError::InvalidName);
        }
        Ok(())
    }
    fn components(&self, path: &[u8]) -> Result<Vec<Vec<u8>>, FsError> {
        let mut result = Vec::new();
        for component in path
            .split(|byte| *byte == b'\\')
            .filter(|part| !part.is_empty())
        {
            self.validate_component(component)?;
            result.push(component.to_vec());
        }
        Ok(result)
    }
    fn walk(
        &self,
        start: NodeId,
        components: &[Vec<u8>],
        insensitive: bool,
    ) -> Result<(NodeId, Option<NodeId>, Vec<u8>), FsError> {
        let mut current = start;
        if components.is_empty() {
            return Ok((start, Some(start), Vec::new()));
        }
        for (index, component) in components.iter().enumerate() {
            let Content::Directory(children) = &self.nodes[&current].content else {
                return Err(FsError::NotDirectory);
            };
            let found = children
                .get(&fold(component))
                .copied()
                .filter(|id| insensitive || self.nodes[id].name == *component);
            if index + 1 == components.len() {
                return Ok((current, found, component.clone()));
            }
            current = found.ok_or(FsError::PathNotFound)?;
        }
        unreachable!()
    }
}

fn fold(bytes: &[u8]) -> Vec<u8> {
    bytes.iter().map(u8::to_ascii_uppercase).collect()
}
fn file_units(length: u64) -> u64 {
    length.div_ceil(ALLOCATION_BYTES)
}
/// Whether a creation request's attributes are modelled: NORMAL alone, or
/// any mix of the kept FAT bits. Anything else (DIRECTORY, device and
/// temporary flags, a NORMAL mixed with others) stays an explicit refusal.
pub fn attributes_supported(attributes: u32) -> bool {
    attributes & !KEPT_ATTRIBUTES == 0 || attributes == FILE_ATTRIBUTE_NORMAL
}
fn file_attributes(attributes: u32, directory: bool) -> u32 {
    let attributes = attributes & KEPT_ATTRIBUTES;
    if directory {
        attributes | FILE_ATTRIBUTE_DIRECTORY
    } else if attributes == 0 {
        FILE_ATTRIBUTE_NORMAL
    } else {
        attributes
    }
}
fn directory_units(children: usize) -> u64 {
    ((children as u64 + 1) * 64)
        .div_ceil(ALLOCATION_BYTES)
        .max(1)
}
fn drive_name(name: &[u8]) -> Result<Vec<u8>, FsError> {
    let name = name.strip_prefix(DOS_PREFIX).unwrap_or(name);
    if name.len() != 2 || !name[0].is_ascii_alphabetic() || name[1] != b':' {
        return Err(FsError::InvalidName);
    }
    Ok(fold(name))
}
fn share_classes(access: u32) -> u32 {
    (u32::from(access & (FILE_READ_DATA | FILE_EXECUTE) != 0) * FILE_SHARE_READ)
        | (u32::from(access & (FILE_WRITE_DATA | FILE_APPEND_DATA) != 0) * FILE_SHARE_WRITE)
        | (u32::from(access & DELETE != 0) * FILE_SHARE_DELETE)
}
fn expand_access(mut access: u32) -> Result<u32, FsError> {
    if access & !(0x001f_01ff | GENERIC_READ | GENERIC_WRITE | GENERIC_EXECUTE | GENERIC_ALL) != 0 {
        return Err(FsError::NotSupported);
    }
    if access & GENERIC_READ != 0 {
        access |= 0x0012_0089;
    }
    if access & GENERIC_WRITE != 0 {
        access |= 0x0012_0116;
    }
    if access & GENERIC_EXECUTE != 0 {
        access |= 0x0012_00a0;
    }
    if access & GENERIC_ALL != 0 {
        access |= 0x001f_01ff;
    }
    Ok(access & 0x001f_01ff)
}
fn validate_options(options: u32, access: u32) -> Result<(), FsError> {
    let allowed = FILE_DIRECTORY_FILE
        | FILE_NON_DIRECTORY_FILE
        | FILE_WRITE_THROUGH
        | FILE_SEQUENTIAL_ONLY
        | FILE_RANDOM_ACCESS
        | SYNC_OPTIONS
        | FILE_OPEN_FOR_BACKUP_INTENT
        | FILE_OPEN_FOR_FREE_SPACE_QUERY;
    if options & !allowed != 0 {
        return Err(FsError::NotSupported);
    }
    if options & (FILE_DIRECTORY_FILE | FILE_NON_DIRECTORY_FILE)
        == FILE_DIRECTORY_FILE | FILE_NON_DIRECTORY_FILE
        || options & SYNC_OPTIONS == SYNC_OPTIONS
        || (options & SYNC_OPTIONS != 0 && access & SYNCHRONIZE == 0)
        || options & (FILE_SEQUENTIAL_ONLY | FILE_RANDOM_ACCESS)
            == FILE_SEQUENTIAL_ONLY | FILE_RANDOM_ACCESS
    {
        return Err(FsError::InvalidParameter);
    }
    Ok(())
}
fn io_position(file: &OpenFile, offset: Option<u64>) -> Result<u64, FsError> {
    match offset {
        Some(offset) if offset <= i64::MAX as u64 => Ok(offset),
        Some(_) => Err(FsError::InvalidParameter),
        None if file.options & SYNC_OPTIONS != 0 => Ok(file.position),
        None => Err(FsError::InvalidParameter),
    }
}

/// `\\Device\\Harddisk0\\PartitionN` followed by nothing or a separator:
/// the partition number and the rest of the path.
fn partition_path(path: &[u8]) -> Option<(u8, &[u8])> {
    if path.len() <= HDD_PREFIX.len() || !path[..HDD_PREFIX.len()].eq_ignore_ascii_case(HDD_PREFIX)
    {
        return None;
    }
    let rest = &path[HDD_PREFIX.len()..];
    let digits = rest.iter().take_while(|byte| byte.is_ascii_digit()).count();
    if digits == 0 || digits > 2 || (rest.len() > digits && rest[digits] != b'\\') {
        return None;
    }
    let number = std::str::from_utf8(&rest[..digits]).ok()?.parse().ok()?;
    Some((number, &rest[digits..]))
}

fn file_node(files: &BTreeMap<FileId, OpenFile>, id: FileId) -> NodeId {
    files[&id].node
}
