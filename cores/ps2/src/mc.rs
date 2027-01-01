//! PlayStation 2 memory card behind SIO2: an 8 MiB page array that answers the
//! command set MCMAN drives, shipped pre-formatted so a game's own MCMAN and
//! MCSERV (guest code) can mount, list and save to it without the Sony browser.
//! On top of the rows sits a small file layer — `mc_open`, `mc_read`,
//! `mc_write`, `mc_remove` and `mc_list` in MCMAN's own directory format —
//! that gives ioman's `mcs0:` and `mcs1:` a save to create, write, read
//! back, delete and list. Renaming stays MCSERV's own guest conversation
//! with MCMAN, not a fileio call.
//!
//! Commands, response framing, page geometry and the formatted-card layout follow
//! the same primary references as the rest of the SIO2 stack, reviewed for
//! behaviour only (no external code is included):
//! <https://github.com/ps2dev/ps2sdk/blob/master/iop/memorycard/mcman/src/mcsio2.c>
//! <https://github.com/ps2dev/ps2sdk/blob/master/iop/memorycard/mcman/src/main.c>
//! <https://github.com/ps2dev/ps2sdk/blob/master/iop/memorycard/mcman/src/ps2mc_fio.c>
//! <https://psi-rockin.github.io/ps2tek/index.html>
//!
//! A page is 528 bytes on the wire: 512 data plus 16 spare (three bytes of ECC
//! per 128-byte block, then four unused bytes). A page whose last spare byte is
//! 0xFF reads as erased and its ECC is skipped, which is how a real card's
//! erased area behaves. Written rows carry the ECC the writer supplied, so a
//! game's own write→read round trip verifies against its own checksums.
//!
//! The ECC code is a linear column code: each data byte maps to one of 256
//! column values, the XOR of the eight hardware column vectors below (this is
//! the same 256-entry table every MCMAN clone ships, generated here from those
//! eight constants rather than copied as a table).
//!
//! The card is one of three devices a physical port carries: slot 0 is the
//! pad, slot 1 the card, and SIO2 names them with SEND3 port fields 0/1 (pad)
//! and 2/3 (card), as MCMAN's `(((port & 1) + 2) & 3)` addressing shows.

/// Data bytes of one page.
pub const PAGE_DATA_BYTES: usize = 512;
/// Spare bytes of one page (three ECC bytes per 128-byte block, then four spare).
pub const PAGE_SPARE_BYTES: usize = 16;
/// One page as it moves over the wire and lives in the card image.
pub const PAGE_ROW_BYTES: usize = PAGE_DATA_BYTES + PAGE_SPARE_BYTES;
/// Pages of an 8 MiB card.
pub const PAGES: usize = 16_384;
/// Pages per erase block (8 KiB, like the flash on a real card).
pub const PAGES_PER_BLOCK: usize = 16;
/// Pages per 1 KiB MCMAN cluster.
pub const PAGES_PER_CLUSTER: usize = 2;
/// Clusters of an 8 MiB card.
pub const CLUSTERS: usize = PAGES / PAGES_PER_CLUSTER;
/// Total bytes of a card image including spare areas.
pub const CARD_BYTES: usize = PAGES * PAGE_ROW_BYTES;

/// The eight generator columns of the card's ECC code. The column of a byte is
/// the XOR of those vectors selected by the byte's bits, which is the same
/// function the published 256-entry table computes.
const ECC_COLUMNS: [u8; 8] = [0x87, 0x96, 0xa5, 0xb4, 0xc3, 0xd2, 0xe1, 0xf0];

/// Column value of one data byte: the XOR of the selected generator columns.
fn column(value: u8) -> u8 {
    let mut result = 0;
    for (bit, generator) in ECC_COLUMNS.iter().enumerate() {
        if value >> bit & 1 != 0 {
            result ^= generator;
        }
    }
    result
}

/// The three ECC bytes of a 128-byte block: XOR of column values, plus the
/// column-parity bit gating the block-position checksums. Same recurrence as
/// MCMAN's `McDataChecksum` (`mcman_xortable` applied byte by byte).
pub fn ecc_of_block(data: &[u8]) -> [u8; 3] {
    let (mut columns, mut inverted_index, mut index) = (0u8, 0u8, 0u8);
    for (position, &byte) in data.iter().take(128).enumerate() {
        let value = column(byte);
        columns ^= value;
        if value & 0x80 != 0 {
            inverted_index ^= !(position as u8);
            index ^= position as u8;
        }
    }
    [!columns & 0x77, !inverted_index & 0x7f, !index & 0x7f]
}

/// Spare bytes of a written page: the ECC of each 128-byte block followed by
/// four bytes that hold no MCMAN meaning. A zero in the last byte keeps the
/// page out of the erased state.
fn spare_of_page(data: &[u8]) -> [u8; PAGE_SPARE_BYTES] {
    let mut spare = [0u8; PAGE_SPARE_BYTES];
    for block in 0..4 {
        let [a, b, c] = ecc_of_block(&data[block * 128..block * 128 + 128]);
        spare[block * 3..block * 3 + 3].copy_from_slice(&[a, b, c]);
    }
    spare
}

fn put_u16(bytes: &mut [u8], at: usize, value: u16) {
    bytes[at..at + 2].copy_from_slice(&value.to_le_bytes());
}

fn put_u32(bytes: &mut [u8], at: usize, value: u32) {
    bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

/// One 1 KiB cluster written into the image: two pages of data with computed
/// spare bytes, mirroring how MCMAN flushes a cache entry.
fn write_cluster(rows: &mut [u8], cluster: usize, data: &[u8; 1024]) {
    for page in 0..PAGES_PER_CLUSTER {
        let page_index = cluster * PAGES_PER_CLUSTER + page;
        let row = page_index * PAGE_ROW_BYTES;
        let offset = page * PAGE_DATA_BYTES;
        rows[row..row + PAGE_DATA_BYTES].copy_from_slice(&data[offset..offset + PAGE_DATA_BYTES]);
        rows[row + PAGE_DATA_BYTES..row + PAGE_ROW_BYTES]
            .copy_from_slice(&spare_of_page(&data[offset..offset + PAGE_DATA_BYTES]));
    }
}

/// Superblock contents (the first 0x152 bytes of page 0) of a standard
/// 8 MiB card as MCMAN's own formatter leaves them: FAT at cluster 17,
/// one indirect-FAT cluster at 16, allocation from cluster 49, backup blocks
/// 1023 and 1022, no bad blocks, PS2 card with ECC support.
fn superblock_cluster() -> [u8; 1024] {
    let mut cluster = [0u8; 1024];
    cluster[0..28].copy_from_slice(b"Sony PS2 Memory Card Format ");
    cluster[28..35].copy_from_slice(b"1.2.0.0");
    put_u16(&mut cluster, 0x28, PAGE_DATA_BYTES as u16);
    put_u16(&mut cluster, 0x2a, PAGES_PER_CLUSTER as u16);
    put_u16(&mut cluster, 0x2c, PAGES_PER_BLOCK as u16);
    put_u32(&mut cluster, 0x30, CLUSTERS as u32);
    put_u32(&mut cluster, 0x34, ALLOC_OFFSET);
    put_u32(&mut cluster, 0x38, ALLOC_END);
    put_u32(&mut cluster, 0x3c, 0); // rootdir_cluster
    put_u32(&mut cluster, 0x40, BACKUP_BLOCK_1 as u32);
    put_u32(&mut cluster, 0x44, BACKUP_BLOCK_2 as u32);
    put_u32(&mut cluster, 0x50, IFC_CLUSTER as u32); // ifc_list[0]: the indirect FAT cluster
    for entry in 0..32 {
        put_u32(&mut cluster, 0xd0 + entry * 4, u32::MAX); // bad_block_list: none
    }
    cluster[0x150] = 0x02; // cardtype: PS2
    cluster[0x151] = 0x2b; // cardflags: as a card answers Get Specs (ECC, bad blocks)
    cluster
}

const IFC_CLUSTER: usize = 16;
const FAT_CLUSTER: usize = 17;
/// Clusters a FAT spans: one per 1024 bytes of FAT, and the card's FAT holds
/// `CLUSTERS * 4` bytes.
const FAT_CLUSTERS: usize = CLUSTERS * 4 / 1024;
/// Clusters in an erase block.
const CLUSTERS_PER_BLOCK: usize = PAGES_PER_BLOCK / PAGES_PER_CLUSTER;
/// The card's backup blocks: the last two blocks, 1022 expected erased.
const BACKUP_BLOCK_1: usize = 1023;
const BACKUP_BLOCK_2: usize = 1022;
/// Cluster immediately after the FAT, which is also the root directory.
const ALLOC_OFFSET: u32 = (FAT_CLUSTER + FAT_CLUSTERS) as u32;
/// Clusters between `ALLOC_OFFSET` and backup block 2.
const ALLOC_END: u32 =
    (BACKUP_BLOCK_2 * CLUSTERS_PER_BLOCK) as u32 - (FAT_CLUSTER + FAT_CLUSTERS) as u32;

/// Cluster entries of a formatted card: entry 0 is the root directory (its own
/// cluster, chain end), clusters up to the backup blocks are free.
fn fat_cluster(cluster_index: usize) -> [u8; 1024] {
    let mut cluster = [0u8; 1024];
    for slot in 0..256 {
        let entry = cluster_index * 256 + slot;
        let value = if entry == 0 {
            0xffff_ffff // root directory: end of chain, in use
        } else if entry < ALLOC_END as usize {
            0x7fff_ffff // free cluster
        } else {
            0 // past the allocation end: unused
        };
        put_u32(&mut cluster, slot * 4, value);
    }
    cluster
}

/// Indirect FAT cluster: the cluster number of each FAT cluster.
fn ifc_cluster() -> [u8; 1024] {
    let mut cluster = [0u8; 1024];
    for index in 0..FAT_CLUSTERS {
        put_u32(&mut cluster, index * 4, (FAT_CLUSTER + index) as u32);
    }
    cluster
}

/// A directory entry as it lives in a 512-byte slot of a directory cluster.
/// `edc` is the XOR of the entry's first 127 bytes, as MCMAN writes it.
fn directory_entry(slot: &mut [u8], mode: u32, length: u32, created: [u8; 8], name: &str) {
    put_u32(slot, 0, mode);
    put_u32(slot, 4, length);
    slot[8..16].copy_from_slice(&created);
    put_u32(slot, 0x10, 0); // cluster
    put_u32(slot, 0x14, 0); // dir_entry
    slot[0x18..0x20].copy_from_slice(&created);
    put_u32(slot, 0x20, 0); // attr
    slot[0x40..0x40 + name.len()].copy_from_slice(name.as_bytes());
    slot[0x40 + name.len()] = 0;
    let edc = slot[..127].iter().fold(0u8, |acc, &byte| acc ^ byte);
    slot[0x7f] = edc;
}

/// Root directory cluster of a freshly formatted card: "." (with the entry
/// count) and "..". MCMAN's `McCreateDirentry(port, slot, 0, 0, 0, NULL)`
/// writes exactly these two entries; the timestamp is the card's own epoch,
/// BCD-encoded.
fn rootdir_cluster() -> [u8; 1024] {
    let mut cluster = [0u8; 1024];
    let epoch = [0x00, 0x00, 0x00, 0x00, 0x04, 0x04, 0x04, 0x20]; // 2004-04-04 00:00:00
    directory_entry(&mut cluster[0..512], 0x8427, 2, epoch, ".");
    directory_entry(&mut cluster[512..1024], 0xa426, 0, epoch, "..");
    cluster
}

/// The image of a freshly formatted 8 MiB card: erased everywhere except the
/// superblock cluster, the indirect FAT cluster, the 32 FAT clusters and the
/// root directory cluster, each stored with its computed ECC. Blocks 0 and 1
/// beyond the superblock, the data area and both backup blocks keep the
/// card's erased state (all 0xFF), which is where MCMAN's formatter leaves
/// them and what `mcman_checkBackupBlocks` expects of backup block 2.
pub fn formatted_image() -> Vec<u8> {
    let mut rows = vec![0xff; CARD_BYTES];
    write_cluster(&mut rows, 0, &superblock_cluster());
    write_cluster(&mut rows, IFC_CLUSTER, &ifc_cluster());
    for index in 0..FAT_CLUSTERS {
        write_cluster(&mut rows, FAT_CLUSTER + index, &fat_cluster(index));
    }
    write_cluster(&mut rows, ALLOC_OFFSET as usize, &rootdir_cluster());
    rows
}

/// One memory card on one port's slot 1, plus the counters a host needs to
/// see a game exercising it.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct MemoryCard {
    present: bool,
    #[serde(with = "savestate::snapshot::bytes")]
    rows: Vec<u8>,
    terminator: u8,
    /// Byte address inside the image (`page * 528 + offset`) the next read or
    /// write chunk starts at; a Start command aims it at a page.
    transfer: usize,
    commands: u64,
    unknown_commands: u64,
    auth_commands: u64,
    bytes_written: u64,
    blocks_erased: u64,
    last_command: u8,
}

impl Default for MemoryCard {
    fn default() -> Self {
        Self::new()
    }
}

impl MemoryCard {
    /// An empty slot: every byte reads 0xFF, as a cardless slot does.
    pub fn new() -> Self {
        Self {
            present: false,
            rows: Vec::new(),
            terminator: TERMINATOR_READY,
            transfer: 0,
            commands: 0,
            unknown_commands: 0,
            auth_commands: 0,
            bytes_written: 0,
            blocks_erased: 0,
            last_command: 0,
        }
    }
    /// Plug in a freshly formatted 8 MiB card.
    pub fn connect_formatted(&mut self) {
        self.connect_image(formatted_image());
    }
    /// Plug in a card hosting these exact rows — 528 bytes of data and ECC
    /// per page, as a host file keeps them. Bytes of another size are refused
    /// and the slot stays as it was.
    pub fn connect_image(&mut self, rows: Vec<u8>) -> bool {
        if rows.len() != CARD_BYTES {
            return false;
        }
        self.present = true;
        self.rows = rows;
        self.terminator = TERMINATOR_READY;
        self.transfer = 0;
        true
    }
    /// The whole card image — data rows and their ECC — for a host that
    /// persists it between runs.
    pub fn image(&self) -> Option<&[u8]> {
        self.present.then_some(self.rows.as_slice())
    }
    /// Unplug the card; its image and counters go with it.
    pub fn disconnect(&mut self) {
        *self = Self::new();
        self.commands = 0;
    }
    pub fn is_present(&self) -> bool {
        self.present
    }
    pub fn commands(&self) -> u64 {
        self.commands
    }
    pub fn unknown_commands(&self) -> u64 {
        self.unknown_commands
    }
    pub fn auth_commands(&self) -> u64 {
        self.auth_commands
    }
    pub fn bytes_written(&self) -> u64 {
        self.bytes_written
    }
    pub fn blocks_erased(&self) -> u64 {
        self.blocks_erased
    }
    pub fn last_command(&self) -> u8 {
        self.last_command
    }
    /// The 512 data bytes of one page, for a host that persists the card.
    pub fn page(&self, page: usize) -> Option<[u8; PAGE_DATA_BYTES]> {
        let row = page.checked_mul(PAGE_ROW_BYTES)?;
        if !self.present || row + PAGE_DATA_BYTES > self.rows.len() {
            return None;
        }
        let mut data = [0u8; PAGE_DATA_BYTES];
        data.copy_from_slice(&self.rows[row..row + PAGE_DATA_BYTES]);
        Some(data)
    }

    /// Answers one MCMAN command packet (the bytes of one SEND3 descriptor,
    /// `0x81`, the command, its arguments, then whatever padding the batch
    /// carries). The reply is exactly `request.len()` bytes, so the SIO2
    /// transfer stays byte-for-byte.
    pub fn handle_packet(&mut self, request: &[u8]) -> Vec<u8> {
        let length = request.len();
        if !self.present || length < 2 || request[0] != 0x81 {
            return vec![0xff; length];
        }
        self.commands += 1;
        let command = request[1];
        self.last_command = command;
        let mut out = vec![0x00u8; 2]; // the card is present: two acknowledge phases
        match command {
            // Probe, erase confirm, read/write end: acknowledge only.
            0x11 | 0x12 | 0x81 => self.terminator_tail(&mut out, length),
            // Aim the next read, write or erase at a page (four bytes, LE,
            // with a byte-XOR checksum the card only has to re-answer past).
            0x21..=0x23 => {
                if length >= 7 {
                    let page = u32::from_le_bytes([request[2], request[3], request[4], request[5]]);
                    self.transfer = (page as usize % PAGES) * PAGE_ROW_BYTES;
                }
                self.terminator_tail(&mut out, length);
            }
            // Get Specs: page size, erase block size, page count and their
            // checksum. The framing byte doubles as the flags byte: a card
            // with ECC support and bad-block lists, erased as 0xFF.
            0x26 => {
                out.push(0x2b);
                out.extend([0x00, 0x02, 0x10, 0x00, 0x00, 0x40, 0x00, 0x00]);
                let checksum = out[3..11].iter().fold(0u8, |acc, &byte| acc ^ byte);
                out.push(checksum);
                out.push(self.terminator);
            }
            // Set and get the terminator every multi-descriptor command ends
            // its answers with.
            0x27 => {
                if length >= 3 {
                    self.terminator = request[2];
                }
                out.push(0x00);
                self.terminator_tail(&mut out, length);
            }
            0x28 => {
                out.push(0x2b);
                out.extend([self.terminator, self.terminator]);
            }
            // A data or spare chunk of the page the Start command aimed at.
            0x42 => {
                let count = if length >= 3 { request[2] as usize } else { 0 };
                let data = &request[3..3 + count.min(length.saturating_sub(3))];
                let end = self.transfer + data.len();
                if end <= self.rows.len() {
                    self.rows[self.transfer..end].copy_from_slice(data);
                    self.bytes_written += data.len() as u64;
                }
                self.transfer = end.min(self.rows.len());
                // The length byte is answered like the command before it, so the card's 0x2B
                // comes fourth and the data, its checksum and the terminator follow it: 134 bytes
                // for a chunk of 128, with the terminator last, where MCMAN looks for them.
                out.extend([0x00, 0x2b]);
                out.resize(out.len() + count, 0x00);
                out.push(data.iter().fold(0u8, |acc, &byte| acc ^ byte));
                out.push(self.terminator);
            }
            0x43 => {
                let count = if length >= 3 { request[2] as usize } else { 0 };
                let end = (self.transfer + count).min(self.rows.len());
                out.extend([0x00, 0x2b]);
                out.extend_from_slice(&self.rows[self.transfer..end]);
                let checksum = self.rows[self.transfer..end]
                    .iter()
                    .fold(0u8, |acc, &byte| acc ^ byte);
                self.transfer = end;
                out.push(checksum);
                out.push(self.terminator);
            }
            // Erase the 8 KiB block the Start command aimed at.
            0x82 => {
                let block = self.transfer / (PAGES_PER_BLOCK * PAGE_ROW_BYTES);
                let start = block * PAGES_PER_BLOCK * PAGE_ROW_BYTES;
                let end = (start + PAGES_PER_BLOCK * PAGE_ROW_BYTES).min(self.rows.len());
                self.rows[start..end].fill(0xff);
                self.blocks_erased += 1;
                self.terminator_tail(&mut out, length);
            }
            // Authentication and boot placeholders: an acknowledge, no Mechacon.
            0xbf | 0xf3 | 0xf7 => {
                if command == 0xf3 {
                    self.auth_commands += 1;
                    self.terminator = TERMINATOR_READY;
                }
                out.push(0x00);
                self.terminator_tail(&mut out, length);
            }
            // MagicGate XOR service. A formatted card only answers so that a
            // probe can get past it; no key material.
            0xf0 => match request.get(2) {
                Some(0x01 | 0x02 | 0x04 | 0x0f | 0x11 | 0x13) => {
                    out.push(0x00);
                    out.push(0x2b);
                    out.extend([0x00; 8]);
                    let end = 11.min(request.len());
                    out.push(request[3..end].iter().fold(0u8, |acc, &byte| acc ^ byte));
                    out.push(self.terminator);
                }
                _ => {
                    out.push(0x00);
                    self.terminator_tail(&mut out, length);
                }
            },
            // PS1 card commands (0x52/0x53/0x57/0x58) and anything else: dead
            // air, so MCMAN's PS1 probe finds no PS1 card on a PS2 card.
            _ => {
                self.unknown_commands += 1;
                return vec![0xff; length];
            }
        }
        out.resize(length, 0x00);
        out.truncate(length);
        out
    }

    /// Pads with zeros up to the framing byte and the terminator, which is how
    // a card ends an acknowledge-only answer.
    fn terminator_tail(&self, out: &mut Vec<u8>, length: usize) {
        if length >= 2 {
            out.resize(length - 2, 0x00);
            out.push(0x2b);
            out.push(self.terminator);
        }
        out.truncate(length);
    }
}

#[cfg(test)]
mod file_tests {
    use super::*;

    fn card() -> MemoryCard {
        let mut card = MemoryCard::new();
        card.connect_formatted();
        card
    }

    #[test]
    fn a_native_save_has_mcman_file_mode() {
        let mut card = card();
        let save = card.mc_open(b"SAVE", true, false).unwrap();
        let entry = card.mc_list().unwrap().into_iter().find(|e| e.entry == save.entry).unwrap();
        assert_eq!(entry.mode & 0x30, 0x10, "file bit set, subdirectory bit clear");
    }

    #[test]
    fn native_fat_links_have_mcmans_allocation_bit() {
        let mut card = card();
        let mut save = card.mc_open(b"SAVE", true, false).unwrap();
        card.mc_write(&mut save, 0, &[0x55; 3000]).unwrap();
        assert_ne!(card.fat_entry(0).unwrap() & 0x8000_0000, 0, "directory continuation must be allocated");
        let next = card.fat_entry(save.cluster).unwrap();
        assert_ne!(next & 0x8000_0000, 0, "file continuation must be allocated");
        assert!((next & 0x7fff_ffff) < ALLOC_END);
    }

    #[test]
    fn mcman_entries_do_not_need_a_ps1_style_xor_seal() {
        let mut card = card();
        let save = card.mc_open(b"SAVE", true, false).unwrap();
        let mut slot = card.read_slot(save.entry).unwrap();
        slot[0x7f] ^= 0xff; // PS2 McFsEntry reserves this byte; only PS1 entries have an EDC here.
        card.write_slot(save.entry, &slot).unwrap();
        assert_eq!(card.mc_open(b"SAVE", false, false), Ok(save));
        assert!(card.mc_list().unwrap().iter().any(|e| e.name == b"SAVE"));
    }

    #[test]
    fn a_full_card_refuses_a_write_without_leaking_its_clusters() {
        let mut card = card();
        let mut save = card.mc_open(b"SAVE", true, false).unwrap();
        let before = card.image().unwrap().to_vec();
        assert_eq!(card.mc_write(&mut save, 0, &vec![0x55; ALLOC_END as usize * 1024]), Err(McError::NoSpace));
        assert!(card.image().unwrap() == before, "a refused write changed the card or leaked allocated clusters");
        assert_eq!(card.mc_open(b"SAVE", false, false).unwrap().size, 0);
    }

    #[test]
    fn cyclic_directory_chains_are_rejected_without_mutation() {
        let mut card = card();
        card.set_fat_entry(0, 0x8000_0000).unwrap();
        let before = card.image().unwrap().to_vec();
        assert_eq!(card.mc_list(), Err(McError::Io));
        assert_eq!(card.mc_open(b"SAVE", true, false), Err(McError::Io));
        assert_eq!(card.mc_remove(b"SAVE"), Err(McError::Io));
        assert!(card.image().unwrap() == before);
    }

    #[test]
    fn a_guest_directory_cannot_be_truncated_or_removed_as_a_save() {
        let mut card = card();
        let mut save = card.mc_open(b"DIRECTORY", true, false).unwrap();
        card.mc_write(&mut save, 0, &[0x55; 1024]).unwrap();
        let mut slot = card.read_slot(save.entry).unwrap();
        put_u32(&mut slot, 0, 0x8427); // A guest-created subdirectory.
        card.write_slot(save.entry, &slot).unwrap();
        let before = card.image().unwrap().to_vec();
        assert_eq!(card.mc_open(b"DIRECTORY", false, true), Err(McError::IsDirectory));
        assert_eq!(card.mc_remove(b"DIRECTORY"), Err(McError::IsDirectory));
        assert_eq!(card.mc_open(b"DIRECTORY/SAVE", true, false), Err(McError::Name));
        assert!(card.image().unwrap() == before);
    }

    #[test]
    fn a_missing_file_lookup_leaves_the_card_unchanged() {
        let mut card = card();
        let before = card.image().unwrap().to_vec();
        assert_eq!(card.mc_open(b"MISSING", false, false), Err(McError::NotFound));
        assert!(card.image().unwrap() == before, "a read-only lookup changed the card image");
    }

    #[test]
    fn deleting_a_low_slot_keeps_later_entries_in_the_directory_extent() {
        let mut card = card();
        card.mc_open(b"FIRST", true, false).unwrap();
        card.mc_open(b"SECOND", true, false).unwrap();
        let last = card.mc_open(b"THIRD", true, false).unwrap();
        card.mc_remove(b"FIRST").unwrap();
        let root = card.read_slot(0).unwrap();
        let count = u32::from_le_bytes(root[4..8].try_into().unwrap());
        assert!(count > last.entry, "MCMAN stops listing at the root's slot count");
        let replacement = card.mc_open(b"AGAIN", true, false).unwrap();
        assert!(replacement.entry < last.entry);
        let root = card.read_slot(0).unwrap();
        assert_eq!(u32::from_le_bytes(root[4..8].try_into().unwrap()), count, "reusing a hole does not extend the directory");
    }
}

/// The terminator a card carries until MCMAN's probe sets its own.
const TERMINATOR_READY: u8 = 0x55;

// The file layer under ioman's `mcs0:` and `mcs1:`. It reads and writes the
// same directory format the formatter above leaves on the card: MCMAN's
// clusters (cluster 0 is the root directory, each 1 KiB), the 512-byte
// directory entries and the FAT entries of `fat_cluster`.
// The root directory only and fixed epoch timestamps — the parts a save
// needs, and nothing a guest MCMAN would have to disagree about.

/// A save file opened on the card: where its bytes start, where its directory
/// entry lives, and how long it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Save {
    /// The file's first cluster in MCMAN's numbering, or `NO_CLUSTER` while
    /// it holds no bytes.
    pub cluster: u32,
    /// The file's directory entry: slot number in the root directory.
    pub entry: u32,
    /// The file's length in bytes.
    pub size: u32,
}

/// One directory entry as `mc_list` hands it out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirEntry {
    /// The entry's slot number in the root directory.
    pub entry: u32,
    /// MCMAN's mode bits: `0x20` says directory, `0x10` says file.
    pub mode: u32,
    /// MCMAN's attribute word.
    pub attr: u32,
    /// A save's length in bytes; the root's own entry counts its entries.
    pub size: u32,
    /// The entry's creation stamp, plain components and a little-endian u16 year.
    pub stamp: [u8; 8],
    pub modified: [u8; 8],
    /// The stored name, without its NUL.
    pub name: Vec<u8>,
}

/// Why a card file operation failed, before ioman bends it into an errno.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum McError {
    /// No card in the slot.
    NoCard,
    /// The named save does not exist.
    NotFound,
    /// This root-only file API cannot treat a directory as a save.
    IsDirectory,
    /// The name is empty, too long, or not a name MCMAN would store.
    Name,
    /// The card holds no free cluster for the bytes.
    NoSpace,
    /// The card's own structures disagree.
    Io,
}

/// A directory entry's slot: two of them fill one 1 KiB cluster.
const SLOT_BYTES: usize = 512;
const SLOTS_PER_DIR_CLUSTER: u32 = (2 * PAGE_DATA_BYTES / SLOT_BYTES) as u32;
/// Offset of a directory entry's name, as `directory_entry` writes it.
const ENTRY_NAME: usize = 0x40;
/// MCMAN's own limit on a save name.
const MAX_SAVE_NAME: usize = 31;
/// The mode MCMAN gives a save file's entry.
const SAVE_MODE: u32 = 0x8417;
/// MCMAN's cluster sentinels, as `fat_cluster` leaves them.
const NO_CLUSTER: u32 = 0xffff_ffff;
const FAT_END: u32 = 0xffff_ffff;
const FAT_FREE: u32 = 0x7fff_ffff;
/// The card's epoch, the timestamp `rootdir_cluster` stamps.
const SAVE_STAMP: [u8; 8] = [0x00, 0x00, 0x00, 0x00, 0x04, 0x04, 0xd4, 0x07];

/// PS2 McFsEntry uses the Exists bit; the PS1's EDC at 0x7f is not part of this format.
fn entry_used(mode: u32) -> bool {
    mode != NO_CLUSTER && mode & 0x8000 != 0
}

/// A name as it waits inside a directory entry, up to its NUL.
fn entry_name(slot: &[u8]) -> &[u8] {
    let field = &slot[ENTRY_NAME..ENTRY_NAME + 32];
    let end = field.iter().position(|&b| b == 0).unwrap_or(field.len());
    &field[..end]
}

/// The save name a path leaves after its slashes and `;1` version, checked
/// the way MCMAN checks it before touching the card.
fn save_name(raw: &[u8]) -> Result<&[u8], McError> {
    let mut name = raw;
    while let Some(b'\\' | b'/') = name.first() {
        name = &name[1..];
    }
    let name = match name.iter().position(|&b| b == b';') {
        Some(cut) => &name[..cut],
        None => name,
    };
    if name.is_empty() || name.len() > MAX_SAVE_NAME || name == b"." || name == b".."
        || name.iter().any(|b| matches!(b, b'/' | b'\\' | 0))
    {
        return Err(McError::Name);
    }
    Ok(name)
}

impl MemoryCard {
    /// The 1 KiB of data of one card cluster (two pages, ECC ignored).
    fn cluster_data(&self, card_cluster: usize) -> Option<[u8; 2 * PAGE_DATA_BYTES]> {
        if !self.present {
            return None;
        }
        let mut data = [0u8; 2 * PAGE_DATA_BYTES];
        for page in 0..PAGES_PER_CLUSTER {
            let row = (card_cluster * PAGES_PER_CLUSTER + page) * PAGE_ROW_BYTES;
            if row + PAGE_DATA_BYTES > self.rows.len() {
                return None;
            }
            data[page * PAGE_DATA_BYTES..(page + 1) * PAGE_DATA_BYTES]
                .copy_from_slice(&self.rows[row..row + PAGE_DATA_BYTES]);
        }
        Some(data)
    }

    /// Store one cluster's 1 KiB with recomputed ECC, counting the bytes as
    /// written so a host file persists the card after a native save.
    fn put_cluster_data(&mut self, card_cluster: usize, data: &[u8; 2 * PAGE_DATA_BYTES]) -> bool {
        if !self.present {
            return false;
        }
        write_cluster(&mut self.rows, card_cluster, data);
        self.bytes_written += (2 * PAGE_DATA_BYTES) as u64;
        true
    }

    fn fat_entry(&self, cluster: u32) -> Option<u32> {
        let data = self.cluster_data(FAT_CLUSTER + cluster as usize / 256)?;
        let at = cluster as usize % 256 * 4;
        Some(u32::from_le_bytes(data[at..at + 4].try_into().unwrap()))
    }

    fn set_fat_entry(&mut self, cluster: u32, value: u32) -> Result<(), McError> {
        let index = FAT_CLUSTER + cluster as usize / 256;
        let mut data = self.cluster_data(index).ok_or(McError::Io)?;
        let at = cluster as usize % 256 * 4;
        data[at..at + 4].copy_from_slice(&value.to_le_bytes());
        self.put_cluster_data(index, &data)
            .then_some(())
            .ok_or(McError::Io)
    }

    /// The chain entry after `cluster`, or None at the chain's end (or when
    /// the card's own entries point nowhere).
    fn fat_next(&self, cluster: u32) -> Option<u32> {
        let next = self.fat_entry(cluster)? & 0x7fff_ffff;
        (next < ALLOC_END).then_some(next)
    }

    /// Validate a complete chain before a directory walk or a destructive change.
    fn chain(&self, mut cluster: u32) -> Result<Vec<u32>, McError> {
        let mut seen = vec![false; ALLOC_END as usize];
        let mut chain = Vec::new();
        while cluster != NO_CLUSTER {
            if cluster >= ALLOC_END || std::mem::replace(&mut seen[cluster as usize], true) {
                return Err(McError::Io);
            }
            chain.push(cluster);
            let next = self.fat_entry(cluster).ok_or(McError::Io)?;
            cluster = if next == FAT_END { NO_CLUSTER } else { next & 0x7fff_ffff };
        }
        Ok(chain)
    }

    /// The first free cluster, chain-ended and erased so no earlier save's
    /// bytes leak through; None when the card is full.
    fn claim_cluster(&mut self) -> Option<u32> {
        for fat in 0..FAT_CLUSTERS {
            let data = self.cluster_data(FAT_CLUSTER + fat)?;
            for slot in 0..256 {
                let cluster = (fat * 256 + slot) as u32;
                if cluster == 0 || cluster >= ALLOC_END {
                    continue; // cluster 0 is the root directory
                }
                let at = slot * 4;
                if u32::from_le_bytes(data[at..at + 4].try_into().unwrap()) == FAT_FREE {
                    self.set_fat_entry(cluster, FAT_END).ok()?;
                    let erased = [0xffu8; 2 * PAGE_DATA_BYTES];
                    self.put_cluster_data(ALLOC_OFFSET as usize + cluster as usize, &erased);
                    return Some(cluster);
                }
            }
        }
        None
    }

    /// The directory cluster of the root chain that holds slot `entry`.
    fn dir_cluster(&self, entry: u32) -> Option<u32> {
        let mut wanted = entry / SLOTS_PER_DIR_CLUSTER;
        let mut cluster = 0;
        while wanted > 0 {
            cluster = self.fat_next(cluster)?;
            wanted -= 1;
        }
        Some(cluster)
    }

    fn read_slot(&self, entry: u32) -> Option<[u8; SLOT_BYTES]> {
        let cluster = self.dir_cluster(entry)?;
        let data = self.cluster_data(ALLOC_OFFSET as usize + cluster as usize)?;
        let at = (entry % SLOTS_PER_DIR_CLUSTER) as usize * SLOT_BYTES;
        let mut slot = [0u8; SLOT_BYTES];
        slot.copy_from_slice(&data[at..at + SLOT_BYTES]);
        Some(slot)
    }

    fn write_slot(&mut self, entry: u32, slot: &[u8; SLOT_BYTES]) -> Result<(), McError> {
        let cluster = self.dir_cluster(entry).ok_or(McError::Io)?;
        let card_cluster = ALLOC_OFFSET as usize + cluster as usize;
        let mut data = self.cluster_data(card_cluster).ok_or(McError::Io)?;
        let at = (entry % SLOTS_PER_DIR_CLUSTER) as usize * SLOT_BYTES;
        data[at..at + SLOT_BYTES].copy_from_slice(slot);
        self.put_cluster_data(card_cluster, &data)
            .then_some(())
            .ok_or(McError::Io)
    }

    /// A file entry as MCMAN creates one.
    fn new_slot(entry: u32, name: &[u8]) -> [u8; SLOT_BYTES] {
        let mut slot = [0u8; SLOT_BYTES];
        put_u32(&mut slot, 0, SAVE_MODE);
        put_u32(&mut slot, 4, 0);
        slot[8..16].copy_from_slice(&SAVE_STAMP);
        put_u32(&mut slot, 0x10, NO_CLUSTER);
        put_u32(&mut slot, 0x14, entry);
        slot[0x18..0x20].copy_from_slice(&SAVE_STAMP);
        put_u32(&mut slot, 0x20, 0);
        slot[ENTRY_NAME..ENTRY_NAME + name.len()].copy_from_slice(name);
        slot[ENTRY_NAME + name.len()] = 0;
        let edc = slot[..127].iter().fold(0u8, |acc, &byte| acc ^ byte);
        slot[0x7f] = edc;
        slot
    }

    /// Open RAW (a path's file part) on the card: an existing save, or a new
    /// entry when CREATE asks for one and TRUNCATE clears a found file.
    pub fn mc_open(&mut self, raw: &[u8], create: bool, truncate: bool) -> Result<Save, McError> {
        if !self.present {
            return Err(McError::NoCard);
        }
        let name = save_name(raw)?;
        let mut free = None;
        let mut entry = 0u32;
        let directory = self.chain(0)?;
        for &cluster in &directory {
            let data = self
                .cluster_data(ALLOC_OFFSET as usize + cluster as usize)
                .ok_or(McError::Io)?;
            for half in 0..SLOTS_PER_DIR_CLUSTER {
                let slot = &data[half as usize * SLOT_BYTES..][..SLOT_BYTES];
                let mode = u32::from_le_bytes(slot[0..4].try_into().unwrap());
                if entry_used(mode) {
                    if name.eq_ignore_ascii_case(entry_name(slot)) {
                        if mode & 0x20 != 0 { return Err(McError::IsDirectory); }
                        let found = Save {
                            cluster: u32::from_le_bytes(slot[0x10..0x14].try_into().unwrap()),
                            entry,
                            size: u32::from_le_bytes(slot[4..8].try_into().unwrap()),
                        };
                        return Ok(if truncate {
                            self.mc_truncate(found)?
                        } else {
                            found
                        });
                    }
                } else if free.is_none() {
                    free = Some(entry);
                }
                entry += 1;
            }
        }
        if !create {
            return Err(McError::NotFound);
        }
        let entry = match free {
            Some(entry) => entry,
            None => {
                let last = *directory.last().ok_or(McError::Io)?;
                let fresh = self.claim_cluster().ok_or(McError::NoSpace)?;
                self.set_fat_entry(last, fresh | 0x8000_0000)?;
                entry
            }
        };
        let slot = Self::new_slot(entry, name);
        self.write_slot(entry, &slot)?;
        // The root's own entry counts the directory's entries.
        let mut root = self.read_slot(0).ok_or(McError::Io)?;
        let count = u32::from_le_bytes(root[4..8].try_into().unwrap());
        put_u32(&mut root, 4, count.max(entry + 1));
        let edc = root[..127].iter().fold(0u8, |acc, &byte| acc ^ byte);
        root[0x7f] = edc;
        self.write_slot(0, &root)?;
        Ok(Save {
            cluster: NO_CLUSTER,
            entry,
            size: 0,
        })
    }

    /// Hand a chain's clusters back to the card.
    fn mc_release_clusters(&mut self, cluster: u32) -> Result<(), McError> {
        for cluster in self.chain(cluster)? {
            self.set_fat_entry(cluster, FAT_FREE)?;
        }
        Ok(())
    }

    /// Empty a save: its account and its clusters, the entry stays.
    fn mc_truncate(&mut self, mut save: Save) -> Result<Save, McError> {
        self.mc_release_clusters(save.cluster)?;
        save.cluster = NO_CLUSTER;
        save.size = 0;
        self.mc_update_dirent(&save)?;
        Ok(save)
    }

    /// Delete a save: its clusters go back to the card and its entry goes
    /// blank. `save_name` already refuses `.` and `..`.
    pub fn mc_remove(&mut self, raw: &[u8]) -> Result<(), McError> {
        if !self.present {
            return Err(McError::NoCard);
        }
        let name = save_name(raw)?;
        let mut entry = 0u32;
        for cluster in self.chain(0)? {
            let data = self
                .cluster_data(ALLOC_OFFSET as usize + cluster as usize)
                .ok_or(McError::Io)?;
            for half in 0..SLOTS_PER_DIR_CLUSTER {
                let slot = &data[half as usize * SLOT_BYTES..][..SLOT_BYTES];
                let mode = u32::from_le_bytes(slot[0..4].try_into().unwrap());
                if entry_used(mode) && name.eq_ignore_ascii_case(entry_name(slot)) {
                    if mode & 0x20 != 0 { return Err(McError::IsDirectory); }
                    self.mc_release_clusters(u32::from_le_bytes(
                        slot[0x10..0x14].try_into().unwrap(),
                    ))?;
                    self.write_slot(entry, &[0u8; SLOT_BYTES])?;
                    // MCMAN's length is the directory's slot extent, including holes.
                    // Shrinking it here hides later live entries from the guest's listing.
                    return Ok(());
                }
                entry += 1;
            }
        }
        Err(McError::NotFound)
    }

    /// The card's directory entries in slot order, `.` and `..` included,
    /// as MCMAN stores them.
    pub fn mc_list(&self) -> Result<Vec<DirEntry>, McError> {
        if !self.present {
            return Err(McError::NoCard);
        }
        let mut out = Vec::new();
        let mut entry = 0u32;
        for cluster in self.chain(0)? {
            let data = self
                .cluster_data(ALLOC_OFFSET as usize + cluster as usize)
                .ok_or(McError::Io)?;
            for half in 0..SLOTS_PER_DIR_CLUSTER {
                let slot = &data[half as usize * SLOT_BYTES..][..SLOT_BYTES];
                let mode = u32::from_le_bytes(slot[0..4].try_into().unwrap());
                if entry_used(mode) {
                    out.push(DirEntry {
                        entry,
                        mode,
                        attr: u32::from_le_bytes(slot[0x20..0x24].try_into().unwrap()),
                        size: u32::from_le_bytes(slot[4..8].try_into().unwrap()),
                        stamp: slot[8..16].try_into().unwrap(),
                        modified: slot[0x18..0x20].try_into().unwrap(),
                        name: entry_name(slot).to_vec(),
                    });
                }
                entry += 1;
            }
        }
        Ok(out)
    }

    /// Refresh the entry after bytes moved: length, first cluster, stamp.
    fn mc_update_dirent(&mut self, save: &Save) -> Result<(), McError> {
        let mut slot = self.read_slot(save.entry).ok_or(McError::Io)?;
        put_u32(&mut slot, 4, save.size);
        put_u32(&mut slot, 0x10, save.cluster);
        slot[0x18..0x20].copy_from_slice(&SAVE_STAMP);
        let edc = slot[..127].iter().fold(0u8, |acc, &byte| acc ^ byte);
        slot[0x7f] = edc;
        self.write_slot(save.entry, &slot)
    }

    /// The cluster holding byte INDEX of the save, extending the chain (and
    /// starting it) when the write walks past what the card had.
    fn mc_cluster_for(&mut self, save: &mut Save, index: u32) -> Result<u32, McError> {
        let mut steps = index / (2 * PAGE_DATA_BYTES as u32);
        let mut cluster = if save.cluster == NO_CLUSTER {
            let fresh = self.claim_cluster().ok_or(McError::NoSpace)?;
            save.cluster = fresh;
            fresh
        } else {
            save.cluster
        };
        while steps > 0 {
            cluster = match self.fat_next(cluster) {
                Some(next) => next,
                None => {
                    let fresh = self.claim_cluster().ok_or(McError::NoSpace)?;
                    self.set_fat_entry(cluster, fresh | 0x8000_0000)?;
                    fresh
                }
            };
            steps -= 1;
        }
        Ok(cluster)
    }

    /// The save's bytes from POSITION, stopping at its end.
    pub fn mc_read(&self, save: &Save, position: u32, want: usize) -> Vec<u8> {
        let start = position.min(save.size);
        let total = (want as u32).min(save.size - start) as usize;
        let mut out = Vec::with_capacity(total);
        let mut index = start;
        let mut cluster = save.cluster;
        // The save's byte at START sits in the START / cluster-th link.
        let mut skip = start / (2 * PAGE_DATA_BYTES as u32);
        while skip > 0 {
            match self.fat_next(cluster) {
                Some(next) => cluster = next,
                None => break,
            }
            skip -= 1;
        }
        if skip > 0 {
            return out;
        }
        while out.len() < total {
            if cluster == NO_CLUSTER || cluster >= ALLOC_END {
                break;
            }
            let Some(data) = self.cluster_data(ALLOC_OFFSET as usize + cluster as usize) else {
                break;
            };
            let within = index as usize % (2 * PAGE_DATA_BYTES);
            let take = (total - out.len()).min(2 * PAGE_DATA_BYTES - within);
            out.extend_from_slice(&data[within..within + take]);
            index += take as u32;
            if (index as usize).is_multiple_of(2 * PAGE_DATA_BYTES) && out.len() < total {
                match self.fat_next(cluster) {
                    Some(next) => cluster = next,
                    None => break,
                }
            }
        }
        out
    }

    /// Write DATA at POSITION (zeros fill a hole past the end), grow the
    /// chain and the file, and leave the entry's account current.
    pub fn mc_write(
        &mut self,
        save: &mut Save,
        position: u32,
        data: &[u8],
    ) -> Result<usize, McError> {
        if !self.present {
            return Err(McError::NoCard);
        }
        if data.is_empty() {
            return Ok(0);
        }
        // Reserve enough capacity before changing bytes or FAT links. A failed full-card write
        // must not leave an unreferenced partial chain behind an unchanged directory entry.
        let wanted = (u64::from(position) + data.len() as u64).div_ceil(1024);
        let existing = self.chain(save.cluster)?.len() as u64;
        let needed = wanted.saturating_sub(existing);
        if needed > 0 {
            let free = (1..ALLOC_END).filter(|&c| self.fat_entry(c) == Some(FAT_FREE)).take(needed as usize).count();
            if (free as u64) < needed { return Err(McError::NoSpace); }
        }
        let mut hole = position.saturating_sub(save.size);
        while hole > 0 {
            let chunk = (hole as usize).min(2 * PAGE_DATA_BYTES);
            self.mc_write_at(save, save.size, &[0u8; 2 * PAGE_DATA_BYTES][..chunk])?;
            hole -= chunk as u32;
        }
        self.mc_write_at(save, position, data)?;
        self.mc_update_dirent(save)?;
        Ok(data.len())
    }

    fn mc_write_at(&mut self, save: &mut Save, position: u32, data: &[u8]) -> Result<(), McError> {
        let mut index = position;
        let mut done = 0usize;
        while done < data.len() {
            let cluster = self.mc_cluster_for(save, index)?;
            let card_cluster = ALLOC_OFFSET as usize + cluster as usize;
            let mut bytes = self.cluster_data(card_cluster).ok_or(McError::Io)?;
            let within = index as usize % (2 * PAGE_DATA_BYTES);
            let take = (data.len() - done).min(2 * PAGE_DATA_BYTES - within);
            bytes[within..within + take].copy_from_slice(&data[done..done + take]);
            if !self.put_cluster_data(card_cluster, &bytes) {
                return Err(McError::Io);
            }
            done += take;
            index += take as u32;
        }
        save.size = save.size.max(position + data.len() as u32);
        Ok(())
    }
}
