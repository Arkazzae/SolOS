//! E: save format v1, little endian. Magic/version, node count, the timestamps
//! of the three fixed directories, then nodes in creation order. Each record
//! names a single component and an earlier parent. Files carry their length,
//! reserved clusters and resident pages. A trailing CRC-32 covers all of it.
use super::*;

// The retail profile has 64 MiB of data, at most 16384 page indices and
// 4096 records with names of at most 42 bytes. One MiB covers that overhead.
pub const MAX_SAVE_BYTES: usize = 65 * 1024 * 1024;
const MAGIC: &[u8; 8] = b"SOLXFS\x01\0";
const FIXED: u32 = 3; // Root, TDATA and UDATA, created by GuestFs::new.

fn crc32(bytes: &[u8]) -> u32 {
    const TABLE: [u32; 256] = {
        let mut table = [0; 256];
        let mut i = 0;
        while i < 256 {
            let mut crc = i as u32;
            let mut bit = 0;
            while bit < 8 {
                crc = (crc >> 1) ^ if crc & 1 == 0 { 0 } else { 0xedb8_8320 };
                bit += 1;
            }
            table[i] = crc;
            i += 1;
        }
        table
    };
    let mut crc = !0u32;
    for &byte in bytes {
        crc = TABLE[(crc as u8 ^ byte) as usize] ^ (crc >> 8);
    }
    !crc
}

struct Input<'a>(&'a [u8]);

impl<'a> Input<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], FsError> {
        let (bytes, rest) = self.0.split_at_checked(n).ok_or(FsError::EndOfFile)?;
        self.0 = rest;
        Ok(bytes)
    }

    fn u32(&mut self) -> Result<u32, FsError> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }

    fn u64(&mut self) -> Result<u64, FsError> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }

    fn timestamps(&mut self, node: &mut Node) -> Result<(), FsError> {
        node.creation_time = self.u64()?;
        node.last_access_time = self.u64()?;
        node.last_write_time = self.u64()?;
        node.change_time = self.u64()?;
        Ok(())
    }

    fn file(&mut self, limits: Limits, available: u64) -> Result<FileData, FsError> {
        let length = self.u64()?;
        let units = self.u64()?;
        let pages = self.u32()?;
        if length > limits.max_file_bytes as u64 || units > file_units(limits.max_file_bytes as u64)
        {
            return Err(FsError::LimitExceeded);
        }
        if units > available {
            return Err(FsError::DiskFull);
        }
        let page_size = DATA_PAGE_BYTES as u64;
        let end = length.div_ceil(page_size);
        if units < file_units(length) || u64::from(pages) > end {
            return Err(FsError::InvalidParameter);
        }
        let mut data = FileData {
            length,
            units,
            pages: BTreeMap::new(),
        };
        for _ in 0..pages {
            let page = self.u64()?;
            if page >= end
                || data
                    .pages
                    .last_key_value()
                    .is_some_and(|(&prev, _)| page <= prev)
            {
                return Err(FsError::InvalidParameter);
            }
            // Never import bytes past EOF that could appear on later growth.
            let n = (length - page * page_size).min(page_size) as usize;
            let bytes = self.take(n)?;
            let mut block = Box::new([0; DATA_PAGE_BYTES]);
            block[..n].copy_from_slice(bytes);
            data.pages.insert(page, block);
        }
        Ok(data)
    }
}

impl GuestFs {
    /// Snapshot the title data volume. A fresh E: has no save file.
    /// No drive links, open handles or game cache partitions are persisted.
    pub fn save_data_volume(&self) -> Option<Vec<u8>> {
        let data = self
            .nodes
            .iter()
            .filter(|(_, n)| n.volume == DATA_PARTITION);
        // Bound the allocation before copying any file pages. Growing the
        // buffer by doubling can otherwise cost a second volume's worth of
        // RAM near the 64 MiB limit. Count partial pages at their full size.
        let mut count = 0u32;
        let mut capacity = MAGIC.len() + 8;
        for (_, node) in data.clone() {
            count += 1;
            capacity = capacity.checked_add(44 + node.name.len())?;
            if let Content::File(file) = &node.content {
                let pages = file.pages.len().checked_mul(8 + DATA_PAGE_BYTES)?;
                capacity = capacity.checked_add(20)?.checked_add(pages)?;
            }
            if capacity > MAX_SAVE_BYTES {
                return None;
            }
        }
        if count == FIXED {
            return None;
        }
        let mut out = Vec::with_capacity(capacity);
        out.extend(MAGIC);
        out.extend(count.to_le_bytes());
        // Compact away node numbers consumed by the other partitions.
        let mut parents = BTreeMap::new();
        for (index, (&id, node)) in (1u32..).zip(data) {
            if index > FIXED {
                let parent: u32 = parents.remove(&id)?;
                out.extend(parent.to_le_bytes());
                out.extend(u32::try_from(node.name.len()).ok()?.to_le_bytes());
                out.extend(&node.name);
                out.extend(node.attributes.to_le_bytes());
            }
            for time in [
                node.creation_time,
                node.last_access_time,
                node.last_write_time,
                node.change_time,
            ] {
                out.extend(time.to_le_bytes());
            }
            match &node.content {
                Content::Directory(children) => {
                    for &child in children.values() {
                        parents.insert(child, index);
                    }
                }
                Content::File(file) => {
                    out.extend(file.length.to_le_bytes());
                    out.extend(file.units.to_le_bytes());
                    out.extend(u32::try_from(file.pages.len()).ok()?.to_le_bytes());
                    for (&page, bytes) in &file.pages {
                        let size = DATA_PAGE_BYTES as u64;
                        let n = (file.length - page * size).min(size) as usize;
                        out.extend(page.to_le_bytes());
                        out.extend_from_slice(&bytes[..n]);
                    }
                }
            }
        }
        out.extend(crc32(&out).to_le_bytes());
        debug_assert!(out.len() <= capacity);
        Some(out)
    }

    /// Build a cold-boot filesystem under the receiver's quota and limits.
    /// The caller can replace the live filesystem only after full validation.
    pub fn with_data_volume(&self, bytes: &[u8]) -> Result<Self, FsError> {
        if bytes.len() > MAX_SAVE_BYTES {
            return Err(FsError::LimitExceeded);
        }
        let split = bytes.len().checked_sub(4).ok_or(FsError::EndOfFile)?;
        let (body, checksum) = bytes.split_at(split);
        if !body.starts_with(MAGIC) || crc32(body).to_le_bytes() != checksum {
            return Err(FsError::UnrecognizedVolume);
        }
        let mut input = Input(&body[MAGIC.len()..]);
        let count = input.u32()?;
        if count < FIXED || count == u32::MAX || count as usize > self.limits.max_nodes {
            return Err(FsError::LimitExceeded);
        }
        let profile = self.volumes[&DATA_PARTITION].profile;
        let mut fs = Self::new(profile, self.limits)?;
        for node in fs.nodes.values_mut() {
            input.timestamps(node)?;
        }
        while fs.next_node <= count {
            fs.restore_node(&mut input)?;
        }
        if !input.0.is_empty() {
            return Err(FsError::InvalidParameter);
        }
        Ok(fs)
    }

    fn restore_node(&mut self, input: &mut Input<'_>) -> Result<(), FsError> {
        let parent = NodeId(input.u32()?);
        let len = input.u32()? as usize;
        let name = input.take(len)?;
        self.validate_path(name)?;
        self.validate_component(name)?;
        let attributes = input.u32()?;
        let directory = attributes & FILE_ATTRIBUTE_DIRECTORY != 0;
        if attributes != file_attributes(attributes, directory) {
            return Err(FsError::InvalidParameter);
        }
        let parent_node = self.nodes.get_mut(&parent).ok_or(FsError::PathNotFound)?;
        let Content::Directory(children) = &mut parent_node.content else {
            return Err(FsError::NotDirectory);
        };
        let key = fold(name);
        if children.contains_key(&key) {
            return Err(FsError::NameCollision);
        }
        let growth = directory_units(children.len() + 1) - directory_units(children.len());
        let volume = self.volumes.get_mut(&DATA_PARTITION).unwrap();
        let free = volume.profile.allocation_units - volume.allocated_units;
        let free = free.checked_sub(growth).ok_or(FsError::DiskFull)?;
        let mut node = Node::new(
            name.to_vec(),
            DATA_PARTITION,
            Content::Directory(BTreeMap::new()),
            attributes,
            0,
        );
        input.timestamps(&mut node)?;
        if !directory {
            node.content = Content::File(input.file(self.limits, free)?);
        }
        if node.units() > free {
            return Err(FsError::DiskFull);
        }
        volume.allocated_units += growth + node.units();
        let id = NodeId(self.next_node);
        children.insert(key, id);
        self.nodes.insert(id, node);
        self.next_node += 1;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn correct_crc_does_not_authorize_invalid_records() {
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
        let fs = GuestFs::new(
            VolumeProfile {
                allocation_units: 6,
                bytes_per_sector: 512,
                sectors_per_allocation_unit: 32,
            },
            Limits::default(),
        )
        .unwrap();
        let check = |name: &[u8], parent: u32, pages: &[u64], extra: &[u8]| {
            let mut out = MAGIC.to_vec();
            out.extend(4u32.to_le_bytes());
            out.extend([0; 96]); // Three fixed directories' timestamps.
            out.extend(parent.to_le_bytes());
            out.extend((name.len() as u32).to_le_bytes());
            out.extend(name);
            out.extend(FILE_ATTRIBUTE_NORMAL.to_le_bytes());
            out.extend([0; 32]);
            out.extend(8192u64.to_le_bytes());
            out.extend(1u64.to_le_bytes());
            out.extend((pages.len() as u32).to_le_bytes());
            for page in pages {
                out.extend(page.to_le_bytes());
                out.extend([1; DATA_PAGE_BYTES]);
            }
            out.extend(extra);
            out.extend(crc32(&out).to_le_bytes());
            fs.with_data_volume(&out).map(|_| ())
        };
        assert_eq!(check(b"OK", 1, &[0, 1], &[]), Ok(()));
        assert_eq!(check(b"OK", 4, &[], &[]), Err(FsError::PathNotFound));
        assert_eq!(check(b"udata", 1, &[], &[]), Err(FsError::NameCollision));
        for name in [b"".as_slice(), b"..", b"a/b", b"a\\b", b"x:", b"a\0"] {
            assert_eq!(check(name, 1, &[], &[]), Err(FsError::InvalidName));
        }
        for pages in [&[0, 0][..], &[1, 0], &[2]] {
            assert_eq!(check(b"bad", 1, pages, &[]), Err(FsError::InvalidParameter));
        }
        assert_eq!(
            check(b"bad", 1, &[], b"trailing"),
            Err(FsError::InvalidParameter)
        );
    }
}
