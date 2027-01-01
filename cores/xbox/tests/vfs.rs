use xbox::vfs::*;

fn volume(units: u64) -> GuestFs {
    GuestFs::new(
        VolumeProfile {
            allocation_units: units,
            bytes_per_sector: 512,
            sectors_per_allocation_unit: 32,
        },
        Limits::default(),
    )
    .unwrap()
}
fn request(path: &[u8]) -> OpenRequest<'_> {
    OpenRequest {
        root: Root::Namespace,
        path,
        case_insensitive: true,
        desired_access: FILE_READ_DATA | SYNCHRONIZE,
        share_access: FILE_SHARE_READ | FILE_SHARE_WRITE,
        options: FILE_SYNCHRONOUS_IO_NONALERT,
        disposition: Disposition::Open,
        file_attributes: 0,
    }
}
fn root(fs: &mut GuestFs) -> FileId {
    let mut req = request(b"\\Device\\Harddisk0\\partition1\\");
    req.options |= FILE_DIRECTORY_FILE | FILE_OPEN_FOR_FREE_SPACE_QUERY;
    fs.open(req).unwrap().id
}
fn create(fs: &mut GuestFs, path: &[u8], directory: bool) -> FileId {
    let mut req = request(path);
    req.disposition = Disposition::Create;
    req.desired_access = GENERIC_READ | GENERIC_WRITE;
    req.options |= if directory {
        FILE_DIRECTORY_FILE
    } else {
        FILE_NON_DIRECTORY_FILE
    };
    fs.open(req).unwrap().id
}

#[test]
fn authentic_partition1_request_size_bytes_and_close_are_real_state() {
    let mut fs = volume(16);
    let file = root(&mut fs);
    assert_eq!(fs.open_count(), 1);
    let size = fs.query_size(file).unwrap();
    assert_eq!(size.total_allocation_units, 16);
    assert_eq!(size.available_allocation_units, 13);
    let bytes = size.to_le_bytes();
    assert_eq!(u64::from_le_bytes(bytes[..8].try_into().unwrap()), 16);
    assert_eq!(u64::from_le_bytes(bytes[8..16].try_into().unwrap()), 13);
    assert_eq!(&bytes[16..20], &32u32.to_le_bytes());
    assert_eq!(&bytes[20..24], &512u32.to_le_bytes());
    assert_eq!(fs.info(file).unwrap().kind, NodeKind::Directory);
    fs.close(file).unwrap();
    assert_eq!(fs.open_count(), 0);
    assert_eq!(fs.close(file), Err(FsError::InvalidHandle));
    assert_eq!(fs.query_size(file), Err(FsError::InvalidHandle));
    let next = root(&mut fs);
    assert_ne!(next, file);
}

#[test]
fn profile_has_no_implicit_capacity_and_requires_a_bounded_16k_geometry() {
    let profile = VolumeProfile {
        allocation_units: 2,
        bytes_per_sector: 512,
        sectors_per_allocation_unit: 32,
    };
    assert!(matches!(
        GuestFs::new(profile, Limits::default()),
        Err(FsError::DiskFull)
    ));
    assert!(matches!(
        GuestFs::new(
            VolumeProfile {
                sectors_per_allocation_unit: 8,
                ..profile
            },
            Limits::default()
        ),
        Err(FsError::NotSupported)
    ));
    assert!(
        GuestFs::new(
            VolumeProfile {
                allocation_units: u64::MAX,
                ..profile
            },
            Limits::default()
        )
        .is_err()
    );
    let limits = Limits {
        max_volume_bytes: 3 * 16384,
        ..Limits::default()
    };
    assert!(matches!(
        GuestFs::new(
            VolumeProfile {
                allocation_units: 4,
                ..profile
            },
            limits
        ),
        Err(FsError::LimitExceeded)
    ));
    assert_eq!(
        GuestFs::new(
            VolumeProfile {
                allocation_units: 3,
                ..profile
            },
            limits
        )
        .unwrap()
        .node_count(),
        3
    );
}

#[test]
fn missing_file_and_intermediate_directory_have_distinct_statuses() {
    let mut fs = volume(10);
    assert_eq!(
        fs.open(request(b"\\Device\\Harddisk0\\Partition1\\missing")),
        Err(FsError::NameNotFound)
    );
    assert_eq!(
        fs.open(request(b"\\Device\\Harddisk0\\Partition1\\missing\\child")),
        Err(FsError::PathNotFound)
    );
    assert_eq!(FsError::NameNotFound.status(), 0xc0000034);
    assert_eq!(FsError::PathNotFound.status(), 0xc000003a);
    assert_eq!(fs.node_count(), 3);
    assert_eq!(fs.open_count(), 0);
}

#[test]
fn dos_links_are_stored_resolved_case_insensitively_and_deleted() {
    let mut fs = volume(10);
    fs.create_symbolic_link(b"\\??\\T:", b"\\Device\\Harddisk0\\Partition1\\TDATA")
        .unwrap();
    assert_eq!(
        fs.create_symbolic_link(b"t:", b"\\Device\\Harddisk0\\Partition1"),
        Err(FsError::NameCollision)
    );
    let mut req = request(b"t:\\");
    req.root = Root::DosDevices;
    req.options |= FILE_DIRECTORY_FILE;
    let file = fs.open(req).unwrap().id;
    assert_eq!(fs.info(file).unwrap().kind, NodeKind::Directory);
    fs.close(file).unwrap();
    fs.delete_symbolic_link(b"\\??\\t:").unwrap();
    assert_eq!(fs.open(req), Err(FsError::PathNotFound));
    assert_eq!(fs.delete_symbolic_link(b"T:"), Err(FsError::NameNotFound));
}

#[test]
fn relative_directory_create_and_exact_lookup_preserve_single_node_identity() {
    let mut fs = volume(10);
    let directory = create(
        &mut fs,
        b"\\Device\\Harddisk0\\Partition1\\TDATA\\5443000d",
        true,
    );
    let mut req = request(b"save.bin");
    req.root = Root::Directory(directory);
    req.disposition = Disposition::Create;
    req.desired_access = GENERIC_ALL;
    let first = fs.open(req).unwrap();
    assert_eq!(first.information, FILE_CREATED);
    fs.close(first.id).unwrap();
    req.disposition = Disposition::OpenIf;
    let second = fs.open(req).unwrap();
    assert_eq!(second.node, first.node);
    assert_eq!(second.information, FILE_OPENED);
    fs.close(second.id).unwrap();
    req.path = b"SAVE.BIN";
    req.case_insensitive = false;
    req.disposition = Disposition::Open;
    assert_eq!(fs.open(req), Err(FsError::NameNotFound));
    req.disposition = Disposition::Create;
    assert_eq!(fs.open(req), Err(FsError::NameCollision));
    assert_eq!(fs.node_count(), 5);
}

#[test]
fn quota_counts_real_directories_files_and_zero_filled_holes() {
    let mut fs = volume(5);
    let file = create(&mut fs, b"\\Device\\Harddisk0\\Partition1\\x", false);
    assert_eq!(fs.query_size(file).unwrap().available_allocation_units, 2);
    fs.write(file, Some(16384), &[0x55]).unwrap();
    assert_eq!(fs.query_size(file).unwrap().available_allocation_units, 0);
    assert_eq!(fs.info(file).unwrap().end_of_file, 16385);
    let info = fs.info(file).unwrap();
    assert_eq!(fs.write(file, Some(32768), &[1]), Err(FsError::DiskFull));
    assert_eq!(fs.info(file).unwrap(), info);
    assert_eq!(fs.node_count(), 4);
    let mut data = vec![0xaa; 16385];
    assert_eq!(fs.read(file, Some(0), &mut data).unwrap(), 16385);
    assert!(data[..16384].iter().all(|v| *v == 0));
    assert_eq!(data[16384], 0x55);
    let mut req = request(b"\\Device\\Harddisk0\\Partition1\\newdir");
    req.options |= FILE_DIRECTORY_FILE;
    req.disposition = Disposition::Create;
    assert_eq!(fs.open(req), Err(FsError::DiskFull));
    assert_eq!(fs.node_count(), 4);
}

#[test]
fn directory_entry_growth_is_charged_without_quota_wraparound() {
    let mut fs = volume(4);
    for index in 0..253 {
        let name = format!("\\Device\\Harddisk0\\Partition1\\f{index}");
        let file = create(&mut fs, name.as_bytes(), false);
        fs.close(file).unwrap();
    }
    let file = root(&mut fs);
    assert_eq!(fs.query_size(file).unwrap().available_allocation_units, 1);
    let extra = create(&mut fs, b"\\Device\\Harddisk0\\Partition1\\extra", false);
    assert_eq!(fs.query_size(extra).unwrap().available_allocation_units, 0);
    assert_eq!(fs.info(file).unwrap().allocation_size, 32768);
}

#[test]
fn sharing_is_symmetric_and_metadata_only_access_does_not_require_read_share() {
    let mut fs = volume(10);
    let path = b"\\Device\\Harddisk0\\Partition1\\x";
    let first = create(&mut fs, path, false);
    let mut req = request(path);
    req.desired_access = FILE_WRITE_DATA | SYNCHRONIZE;
    req.share_access = FILE_SHARE_WRITE;
    assert_eq!(fs.open(req), Err(FsError::SharingViolation)); // existing reader denied by new share
    fs.close(first).unwrap();
    req.share_access = FILE_SHARE_READ;
    let writer = fs.open(req).unwrap().id;
    req.desired_access = FILE_READ_DATA | SYNCHRONIZE;
    req.share_access = FILE_SHARE_READ | FILE_SHARE_WRITE;
    let reader = fs.open(req).unwrap().id;
    req.desired_access = FILE_WRITE_DATA | SYNCHRONIZE;
    assert_eq!(fs.open(req), Err(FsError::SharingViolation)); // existing writer excludes new writers
    fs.close(reader).unwrap();
    fs.close(writer).unwrap();
    req.desired_access = FILE_READ_ATTRIBUTES;
    req.options = 0;
    req.share_access = 0;
    let metadata = fs.open(req).unwrap().id;
    let mut buf = [0];
    assert_eq!(
        fs.read(metadata, Some(0), &mut buf),
        Err(FsError::AccessDenied)
    );
    req.share_access = 7;
    assert!(fs.open(req).is_ok());
}

#[test]
fn denied_overwrite_and_invalid_options_do_not_truncate_or_allocate_handles() {
    let mut fs = volume(10);
    let path = b"\\Device\\Harddisk0\\Partition1\\x";
    let file = create(&mut fs, path, false);
    fs.write(file, None, &[1, 2, 3]).unwrap();
    fs.close(file).unwrap();
    let mut req = request(path);
    req.disposition = Disposition::Overwrite;
    assert_eq!(fs.open(req), Err(FsError::AccessDenied));
    req.disposition = Disposition::Open;
    req.options |= 0x1000; // delete-on-close is not silently ignored
    assert_eq!(fs.open(req), Err(FsError::NotSupported));
    req.options = FILE_SYNCHRONOUS_IO_NONALERT;
    req.desired_access = FILE_READ_DATA;
    assert_eq!(fs.open(req), Err(FsError::InvalidParameter));
    req.desired_access |= SYNCHRONIZE;
    let file = fs.open(req).unwrap().id;
    let mut data = [0; 3];
    fs.read(file, None, &mut data).unwrap();
    assert_eq!(data, [1, 2, 3]);
    assert_eq!(fs.open_count(), 1);
}

#[test]
fn overwrite_reclaims_quota_after_share_and_access_checks() {
    let mut fs = volume(4);
    let path = b"\\Device\\Harddisk0\\Partition1\\x";
    let file = create(&mut fs, path, false);
    fs.write(file, None, &[7]).unwrap();
    fs.close(file).unwrap();
    let mut req = request(path);
    req.desired_access = GENERIC_WRITE;
    req.disposition = Disposition::Overwrite;
    let opened = fs.open(req).unwrap();
    assert_eq!(opened.information, FILE_OVERWRITTEN);
    assert_eq!(fs.info(opened.id).unwrap().end_of_file, 0);
    assert_eq!(
        fs.query_size(opened.id).unwrap().available_allocation_units,
        1
    );
    assert_eq!(fs.node_count(), 4);
}

#[test]
fn short_read_eof_position_and_append_only_rights_are_stateful() {
    let mut fs = volume(10);
    let path = b"\\Device\\Harddisk0\\Partition1\\x";
    let file = create(&mut fs, path, false);
    fs.write(file, None, b"abc").unwrap();
    let mut buffer = [0xee; 5];
    assert_eq!(fs.read(file, Some(1), &mut buffer).unwrap(), 2);
    assert_eq!(buffer, [b'b', b'c', 0xee, 0xee, 0xee]);
    assert_eq!(fs.read(file, None, &mut buffer), Err(FsError::EndOfFile));
    assert_eq!(fs.info(file).unwrap().position, 3);
    fs.close(file).unwrap();
    let mut req = request(path);
    req.desired_access = FILE_APPEND_DATA | SYNCHRONIZE;
    let append = fs.open(req).unwrap().id;
    fs.write(append, Some(0), b"d").unwrap();
    assert_eq!(fs.info(append).unwrap().position, 4);
    fs.close(append).unwrap();
    let file = fs.open(request(path)).unwrap().id;
    assert_eq!(fs.read(file, None, &mut buffer).unwrap(), 4);
    assert_eq!(&buffer[..4], b"abcd");
}

#[test]
fn link_loops_and_namespace_escape_are_bounded_and_never_host_paths() {
    let mut fs = volume(10);
    fs.create_symbolic_link(b"X:", b"\\??\\Y:").unwrap();
    fs.create_symbolic_link(b"Y:", b"\\??\\X:").unwrap();
    assert_eq!(fs.open(request(b"\\??\\X:\\a")), Err(FsError::LinkLoop));
    for path in [
        b"/etc/passwd".as_slice(),
        b"\\Device\\Harddisk0\\Partition1\\..\\secret".as_slice(),
        b"\\Device\\Harddisk0\\Partition1\\a\0b".as_slice(),
    ] {
        assert!(fs.open(request(path)).is_err());
    }
    assert_eq!(fs.open_count(), 0);
    assert_eq!(fs.node_count(), 3);
}

#[test]
fn directory_file_type_errors_and_per_operation_limits_are_explicit() {
    let mut fs = volume(10);
    let root_path = b"\\Device\\Harddisk0\\Partition1\\";
    let mut req = request(root_path);
    req.options |= FILE_NON_DIRECTORY_FILE;
    assert_eq!(fs.open(req), Err(FsError::IsDirectory));
    let file = create(&mut fs, b"\\Device\\Harddisk0\\Partition1\\x", false);
    let mut req = request(b"\\Device\\Harddisk0\\Partition1\\x");
    req.options |= FILE_DIRECTORY_FILE;
    assert_eq!(fs.open(req), Err(FsError::NotDirectory));
    let mut req = request(b"child");
    req.root = Root::Directory(file);
    assert_eq!(fs.open(req), Err(FsError::NotDirectory));
    let limits = Limits {
        max_nodes: 3,
        max_open_files: 1,
        max_links: 1,
        max_io_bytes: 2,
        ..Limits::default()
    };
    let mut fs = GuestFs::new(
        VolumeProfile {
            allocation_units: 10,
            bytes_per_sector: 512,
            sectors_per_allocation_unit: 32,
        },
        limits,
    )
    .unwrap();
    let file = root(&mut fs);
    assert_eq!(fs.open(request(root_path)), Err(FsError::LimitExceeded));
    fs.close(file).unwrap();
    let mut req = request(b"\\Device\\Harddisk0\\Partition1\\new");
    req.disposition = Disposition::Create;
    assert_eq!(fs.open(req), Err(FsError::LimitExceeded));
}

#[test]
fn sparse_extension_charges_logical_quota_and_allocates_only_touched_pages() {
    let mut fs = volume(4096);
    let file = create(&mut fs, b"\\Device\\Harddisk0\\Partition1\\sparse", false);
    fs.write(file, Some(60 * 1024 * 1024), &[0x99]).unwrap();
    assert_eq!(fs.resident_data_bytes(), 4096);
    assert_eq!(
        fs.query_size(file).unwrap().available_allocation_units,
        4096 - 3 - 3841
    );
    let mut hole = [0xff; 8];
    fs.read(file, Some(50 * 1024 * 1024), &mut hole).unwrap();
    assert_eq!(hole, [0; 8]);
    fs.write(file, Some(4094), &[1, 2, 3, 4]).unwrap();
    assert_eq!(fs.resident_data_bytes(), 3 * 4096);
    let mut crossing = [0; 4];
    fs.read(file, Some(4094), &mut crossing).unwrap();
    assert_eq!(crossing, [1, 2, 3, 4]);
    fs.close(file).unwrap();
    assert_eq!(fs.resident_data_bytes(), 3 * 4096);
}

#[test]
fn title_meta_system_open_if_has_real_metadata_and_preserves_it_when_reopened() {
    let mut fs = volume(16);
    fs.set_system_time(0x0123_4567_89ab_cdef);
    let title = create(
        &mut fs,
        b"\\Device\\Harddisk0\\Partition1\\UDATA\\5443000d",
        true,
    );
    assert_eq!(fs.info(title).unwrap().attributes, FILE_ATTRIBUTE_DIRECTORY);
    let mut req = request(b"TitleMeta.xbx");
    req.root = Root::Directory(title);
    req.desired_access = GENERIC_WRITE | SYNCHRONIZE;
    req.file_attributes = FILE_ATTRIBUTE_SYSTEM;
    req.disposition = Disposition::OpenIf;
    req.options |= FILE_WRITE_THROUGH;
    let created = fs.open(req).unwrap();
    assert_eq!(created.information, FILE_CREATED);
    let initial = fs.info(created.id).unwrap();
    assert_eq!(initial.attributes, 4);
    assert_eq!(initial.creation_time, 0x0123_4567_89ab_cdef);
    assert_eq!(initial.last_access_time, initial.creation_time);
    assert_eq!(initial.last_write_time, initial.creation_time);
    assert_eq!(initial.change_time, initial.creation_time);
    fs.write(created.id, None, b"meta").unwrap();
    let written = fs.info(created.id).unwrap();
    let free = fs
        .query_size(created.id)
        .unwrap()
        .available_allocation_units;
    fs.close(created.id).unwrap();
    fs.set_system_time(0x4567_89ab_cdef_0123);
    req.file_attributes = FILE_ATTRIBUTE_NORMAL;
    let opened = fs.open(req).unwrap();
    assert_eq!(opened.information, FILE_OPENED);
    assert_eq!(opened.node, created.node);
    let preserved = fs.info(opened.id).unwrap();
    assert_eq!(preserved.attributes, FILE_ATTRIBUTE_SYSTEM);
    assert_eq!(preserved.creation_time, written.creation_time);
    assert_eq!(preserved.last_access_time, written.last_access_time);
    assert_eq!(preserved.last_write_time, written.last_write_time);
    assert_eq!(preserved.change_time, written.change_time);
    assert_eq!(preserved.end_of_file, 4);
    assert_eq!(
        fs.query_size(opened.id).unwrap().available_allocation_units,
        free
    );
}

#[test]
fn read_write_and_parent_metadata_follow_only_the_explicit_guest_clock() {
    let mut fs = volume(4);
    let parent = root(&mut fs);
    assert_eq!(fs.info(parent).unwrap().creation_time, 0);
    fs.set_system_time(11);
    let file = create(&mut fs, b"\\Device\\Harddisk0\\Partition1\\timed", false);
    assert_eq!(fs.info(parent).unwrap().last_write_time, 11);
    assert_eq!(fs.info(parent).unwrap().change_time, 11);
    assert_eq!(fs.info(file).unwrap().attributes, FILE_ATTRIBUTE_NORMAL);
    fs.set_system_time(22);
    fs.write(file, None, b"x").unwrap();
    let written = fs.info(file).unwrap();
    assert_eq!(
        (
            written.creation_time,
            written.last_access_time,
            written.last_write_time,
            written.change_time
        ),
        (11, 11, 22, 22)
    );
    fs.set_system_time(33);
    let mut output = [0];
    fs.read(file, Some(0), &mut output).unwrap();
    let read = fs.info(file).unwrap();
    assert_eq!(output, [b'x']);
    assert_eq!(
        (
            read.creation_time,
            read.last_access_time,
            read.last_write_time,
            read.change_time
        ),
        (11, 33, 22, 22)
    );
    fs.set_system_time(44);
    assert_eq!(fs.write(file, Some(16384), &[1]), Err(FsError::DiskFull));
    assert_eq!(fs.info(file).unwrap(), read);
    assert_eq!(fs.read(file, None, &mut output), Err(FsError::EndOfFile));
    assert_eq!(fs.info(file).unwrap(), read);
    fs.write(file, None, &[]).unwrap();
    fs.read(file, Some(0), &mut []).unwrap();
    // A successful zero-byte I/O may set the synchronous position, but does
    // not claim data was accessed or written at a new time.
    let zero = fs.info(file).unwrap();
    assert_eq!(
        (
            zero.last_access_time,
            zero.last_write_time,
            zero.change_time
        ),
        (33, 22, 22)
    );
    fs.set_system_time(5); // system-clock corrections can move backward
    fs.write(file, Some(0), b"y").unwrap();
    assert_eq!(fs.info(file).unwrap().last_write_time, 5);
}

#[test]
fn overwrite_ors_system_flag_while_supersede_replaces_metadata() {
    let mut fs = volume(5);
    let path = b"\\Device\\Harddisk0\\Partition1\\meta";
    fs.set_system_time(10);
    let mut req = request(path);
    req.desired_access = GENERIC_ALL;
    req.file_attributes = FILE_ATTRIBUTE_SYSTEM;
    req.disposition = Disposition::Create;
    let old = fs.open(req).unwrap().id;
    fs.write(old, None, b"data").unwrap();
    fs.close(old).unwrap();
    fs.set_system_time(20);
    req.file_attributes = FILE_ATTRIBUTE_NORMAL;
    req.disposition = Disposition::Overwrite;
    let overwritten = fs.open(req).unwrap();
    assert_eq!(overwritten.information, FILE_OVERWRITTEN);
    let info = fs.info(overwritten.id).unwrap();
    assert_eq!(info.attributes, FILE_ATTRIBUTE_SYSTEM);
    assert_eq!(
        (
            info.creation_time,
            info.last_access_time,
            info.last_write_time,
            info.change_time
        ),
        (10, 10, 20, 20)
    );
    assert_eq!(info.end_of_file, 0);
    fs.close(overwritten.id).unwrap();
    fs.set_system_time(30);
    req.disposition = Disposition::Supersede;
    let superseded = fs.open(req).unwrap();
    assert_eq!(superseded.information, FILE_SUPERSEDED);
    let info = fs.info(superseded.id).unwrap();
    assert_eq!(info.attributes, FILE_ATTRIBUTE_NORMAL);
    assert_eq!(
        (
            info.creation_time,
            info.last_access_time,
            info.last_write_time,
            info.change_time
        ),
        (30, 30, 30, 30)
    );
    assert_eq!(
        fs.query_size(superseded.id)
            .unwrap()
            .available_allocation_units,
        2
    );
}

#[test]
fn unmodelled_attributes_cannot_silently_change_existing_files() {
    let mut fs = volume(8);
    let path = b"\\Device\\Harddisk0\\Partition1\\existing";
    let file = create(&mut fs, path, false);
    fs.write(file, None, b"keep").unwrap();
    let before = fs.info(file).unwrap();
    fs.set_system_time(77);
    for attributes in [0x10, 0x84, 0x100, 0xffff_ffff] {
        let mut req = request(path);
        req.desired_access = GENERIC_ALL;
        req.disposition = Disposition::OverwriteIf;
        req.file_attributes = attributes;
        assert_eq!(fs.open(req), Err(FsError::NotSupported));
        assert_eq!(fs.info(file).unwrap(), before);
        assert_eq!(fs.node_count(), 4);
        assert_eq!(fs.open_count(), 1);
    }
}

#[test]
fn network_open_information_serializes_guest_metadata_in_56_bytes() {
    let mut fs = volume(8);
    fs.set_system_time(0x0102_0304_0506_0708);
    let file = create(&mut fs, b"\\Device\\Harddisk0\\Partition1\\network", false);
    fs.set_system_time(0x1112_1314_1516_1718);
    fs.write(file, Some(4095), &[1, 2]).unwrap();
    fs.set_system_time(0x2122_2324_2526_2728);
    let mut data = [0; 2];
    fs.read(file, Some(4095), &mut data).unwrap();
    let bytes = fs.info(file).unwrap().network_open_information();
    assert_eq!(&bytes[0..8], &[8, 7, 6, 5, 4, 3, 2, 1]);
    assert_eq!(
        &bytes[8..16],
        &[0x28, 0x27, 0x26, 0x25, 0x24, 0x23, 0x22, 0x21]
    );
    assert_eq!(
        &bytes[16..24],
        &[0x18, 0x17, 0x16, 0x15, 0x14, 0x13, 0x12, 0x11]
    );
    assert_eq!(&bytes[24..32], &bytes[16..24]);
    assert_eq!(u64::from_le_bytes(bytes[32..40].try_into().unwrap()), 16384);
    assert_eq!(u64::from_le_bytes(bytes[40..48].try_into().unwrap()), 4097);
    assert_eq!(&bytes[48..52], &[0x80, 0, 0, 0]);
    assert_eq!(&bytes[52..56], &[0; 4]);
}

#[test]
fn archive_hidden_and_readonly_are_kept_and_reported() {
    let mut fs = volume(8);
    for (requested, kept) in [
        (FILE_ATTRIBUTE_ARCHIVE, FILE_ATTRIBUTE_ARCHIVE),
        (FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_ARCHIVE, 0x22),
        (FILE_ATTRIBUTE_READONLY | FILE_ATTRIBUTE_SYSTEM, 5),
        (FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_NORMAL),
    ] {
        let path = format!("\\Device\\Harddisk0\\Partition1\\f{requested:x}");
        let mut req = request(path.as_bytes());
        req.disposition = Disposition::Create;
        req.desired_access = GENERIC_READ | GENERIC_WRITE;
        req.options |= FILE_NON_DIRECTORY_FILE;
        req.file_attributes = requested;
        let file = fs.open(req).unwrap().id;
        assert_eq!(fs.info(file).unwrap().attributes, kept);
        // The network-open record carries them at offset 48.
        let bytes = fs.info(file).unwrap().network_open_information();
        assert_eq!(u32::from_le_bytes(bytes[48..52].try_into().unwrap()), kept);
    }
}

#[test]
fn a_readonly_file_opens_to_read_but_not_to_write_delete_or_replace() {
    let mut fs = volume(8);
    let path = b"\\Device\\Harddisk0\\Partition1\\locked";
    let mut req = request(path);
    req.disposition = Disposition::Create;
    req.desired_access = GENERIC_READ | GENERIC_WRITE;
    req.options |= FILE_NON_DIRECTORY_FILE;
    req.file_attributes = FILE_ATTRIBUTE_READONLY | FILE_ATTRIBUTE_ARCHIVE;
    let created = fs.open(req).unwrap().id;
    fs.write(created, None, b"data").unwrap();
    // Reading is fine, and the existing attributes stay.
    let mut read = request(path);
    read.options |= FILE_NON_DIRECTORY_FILE;
    let opened = fs.open(read).unwrap();
    assert_eq!(fs.info(opened.id).unwrap().attributes, 0x21);
    for (access, disposition) in [
        (GENERIC_WRITE, Disposition::Open),
        (FILE_APPEND_DATA, Disposition::Open),
        (DELETE, Disposition::Open),
        (GENERIC_ALL, Disposition::Open),
        (FILE_READ_DATA, Disposition::Overwrite),
        (FILE_READ_DATA, Disposition::OverwriteIf),
        (FILE_READ_DATA, Disposition::Supersede),
    ] {
        let mut req = request(path);
        req.desired_access = access | SYNCHRONIZE;
        req.disposition = disposition;
        req.options |= FILE_NON_DIRECTORY_FILE;
        assert_eq!(
            fs.open(req),
            Err(FsError::AccessDenied),
            "{access:#x} {disposition:?}"
        );
    }
    // The contents are untouched.
    let mut bytes = [0; 4];
    assert_eq!(fs.read(opened.id, Some(0), &mut bytes), Ok(4));
    assert_eq!(&bytes, b"data");
    // Overwriting a writable file ORs the requested bits into its own.
    let plain = b"\\Device\\Harddisk0\\Partition1\\plain";
    let mut req = request(plain);
    req.disposition = Disposition::Create;
    req.desired_access = GENERIC_READ | GENERIC_WRITE;
    req.options |= FILE_NON_DIRECTORY_FILE;
    req.file_attributes = FILE_ATTRIBUTE_ARCHIVE;
    fs.open(req).unwrap();
    let mut req = request(plain);
    req.disposition = Disposition::Overwrite;
    req.desired_access = GENERIC_WRITE;
    req.options |= FILE_NON_DIRECTORY_FILE;
    req.file_attributes = FILE_ATTRIBUTE_HIDDEN;
    let again = fs.open(req).unwrap();
    assert_eq!(fs.info(again.id).unwrap().attributes, 0x22);
}

#[test]
fn set_end_of_file_updates_shared_length_and_quota_without_moving_the_cursor() {
    let mut fs = volume(5);
    let path = b"\\Device\\Harddisk0\\Partition1\\Data";
    let file = create(&mut fs, path, false);
    let reader = fs.open(request(path)).unwrap().id;
    fs.write(file, Some(4094), &[1, 2, 3, 4]).unwrap();
    assert_eq!(fs.set_end_of_file(reader, 0), Err(FsError::AccessDenied));
    fs.set_end_of_file(file, 4095).unwrap();
    assert_eq!(fs.info(file).unwrap().position, 4098);
    assert_eq!(fs.info(reader).unwrap().end_of_file, 4095);
    assert_eq!(fs.resident_data_bytes(), 4096);
    fs.set_end_of_file(file, 16385).unwrap();
    assert_eq!(fs.resident_data_bytes(), 4096);
    let mut bytes = [0xff; 4];
    fs.read(reader, Some(4094), &mut bytes).unwrap();
    assert_eq!(bytes, [1, 0, 0, 0]);
    assert_eq!(fs.query_size(file).unwrap().available_allocation_units, 0);
    assert_eq!(fs.set_end_of_file(file, 32769), Err(FsError::DiskFull));
    assert_eq!(fs.info(reader).unwrap().end_of_file, 16385);
    fs.set_end_of_file(file, 0).unwrap();
    assert_eq!(fs.resident_data_bytes(), 0);
    assert_eq!(fs.query_size(file).unwrap().available_allocation_units, 2);
}

#[test]
fn allocation_reserves_units_without_extending_eof_or_charging_writes_twice() {
    let mut fs = volume(5);
    let file = create(&mut fs, b"\\Device\\Harddisk0\\Partition1\\Reserve", false);
    fs.set_allocation(file, 17000).unwrap();
    let info = fs.info(file).unwrap();
    assert_eq!((info.end_of_file, info.allocation_size), (0, 32768));
    assert_eq!(fs.query_size(file).unwrap().available_allocation_units, 0);
    assert_eq!(fs.resident_data_bytes(), 0);
    fs.write(file, None, &[1, 2, 3]).unwrap();
    fs.set_end_of_file(file, 17000).unwrap();
    fs.write(file, Some(16999), &[4]).unwrap();
    assert_eq!(fs.set_allocation(file, 33000), Err(FsError::DiskFull));
    fs.set_allocation(file, 2).unwrap();
    assert_eq!(fs.query_size(file).unwrap().available_allocation_units, 1);
    let info = fs.info(file).unwrap();
    assert_eq!((info.end_of_file, info.allocation_size), (2, 16384));
    fs.set_end_of_file(file, 3).unwrap();
    let mut bytes = [0xff; 3];
    fs.read(file, Some(0), &mut bytes).unwrap();
    assert_eq!(bytes, [1, 2, 0]);
}

#[test]
fn e_save_ignores_cache_handles_and_drive_links() {
    let mut fs = volume(8);
    assert!(fs.save_data_volume().is_none());
    fs.format_volume(
        3,
        VolumeProfile {
            allocation_units: 4,
            bytes_per_sector: 512,
            sectors_per_allocation_unit: 32,
        },
    )
    .unwrap();
    let cache = create(&mut fs, b"\\Device\\Harddisk0\\Partition3\\cache", false);
    fs.write(cache, None, b"transient").unwrap();
    fs.create_symbolic_link(b"U:", b"\\Device\\Harddisk0\\Partition1\\UDATA")
        .unwrap();
    assert!(fs.save_data_volume().is_none());

    fs.set_system_time(10);
    let dir = create(&mut fs, b"\\??\\U:\\Title", true);
    let path = b"\\??\\U:\\Title\\Zeta";
    let mut req = request(path);
    req.disposition = Disposition::Create;
    req.desired_access = GENERIC_WRITE;
    req.file_attributes = FILE_ATTRIBUTE_SYSTEM | FILE_ATTRIBUTE_READONLY;
    let slot = fs.open(req).unwrap().id;
    fs.set_system_time(20);
    fs.write(slot, Some(8193), b"saved").unwrap();
    fs.set_allocation(slot, 3 * 16384).unwrap();
    create(&mut fs, b"\\??\\U:\\Title\\Alpha", false);
    let entries = fs.list_directory(dir).unwrap();
    let bytes = fs.save_data_volume().unwrap();
    assert!(bytes.len() < 1024);
    assert!(!bytes.windows(9).any(|w| w == b"transient"));

    let mut boot = volume(8).with_data_volume(&bytes).unwrap();
    assert_eq!(boot.open_count(), 0);
    assert!(!boot.has_volume(3));
    assert_eq!(boot.symbolic_link_target(b"U:"), Err(FsError::NameNotFound));
    assert_eq!(boot.save_data_volume().as_deref(), Some(bytes.as_slice()));
    assert_eq!(boot.resident_data_bytes(), 4096);
    let parent = boot
        .open(request(b"\\Device\\Harddisk0\\Partition1\\UDATA\\TITLE"))
        .unwrap()
        .id;
    assert_eq!(boot.list_directory(parent).unwrap(), entries);
    assert_eq!(
        boot.query_size(parent).unwrap(),
        fs.query_size(dir).unwrap()
    );
    let mut req = request(b"zeta");
    req.root = Root::Directory(parent);
    let slot = boot.open(req).unwrap().id;
    assert_eq!(boot.info(slot).unwrap().position, 0);
    let mut data = [0xff; 8];
    assert_eq!(boot.read(slot, Some(8190), &mut data), Ok(8));
    assert_eq!(&data, b"\0\0\0saved");
    req.desired_access = GENERIC_WRITE;
    assert_eq!(boot.open(req), Err(FsError::AccessDenied));
}

#[test]
fn restoring_an_e_save_enforces_the_receivers_quota_and_limits() {
    let mut fs = volume(12);
    let file = create(&mut fs, b"\\Device\\Harddisk0\\Partition1\\Player", false);
    fs.set_end_of_file(file, 8192).unwrap();
    fs.set_allocation(file, 5 * 16384).unwrap();
    let saved = fs.save_data_volume().unwrap();
    assert!(matches!(
        volume(7).with_data_volume(&saved),
        Err(FsError::DiskFull)
    ));
    let larger = volume(8).with_data_volume(&saved).unwrap();
    assert_eq!(larger.resident_data_bytes(), 0);
    for limits in [
        Limits {
            max_nodes: 3,
            ..Limits::default()
        },
        Limits {
            max_file_bytes: 4096,
            ..Limits::default()
        },
        Limits {
            max_component_bytes: 5,
            ..Limits::default()
        },
        Limits {
            max_path_bytes: 5,
            ..Limits::default()
        },
    ] {
        let profile = VolumeProfile {
            allocation_units: 12,
            bytes_per_sector: 512,
            sectors_per_allocation_unit: 32,
        };
        let empty = GuestFs::new(profile, limits).unwrap();
        assert!(empty.with_data_volume(&saved).is_err());
        assert!(empty.save_data_volume().is_none());
    }
}

#[test]
fn a_damaged_save_never_changes_the_live_volume() {
    let mut fs = volume(6);
    let file = create(&mut fs, b"\\Device\\Harddisk0\\Partition1\\Data", false);
    fs.write(file, None, b"stable").unwrap();
    let original = fs.save_data_volume().unwrap();
    for cut in 0..original.len() {
        assert!(fs.with_data_volume(&original[..cut]).is_err());
    }
    for i in 0..original.len() {
        let mut bad = original.clone();
        bad[i] ^= 0x80;
        assert!(fs.with_data_volume(&bad).is_err());
    }
    assert_eq!(fs.open_count(), 1);
    assert_eq!(fs.info(file).unwrap().position, 6);
    assert_eq!(fs.save_data_volume(), Some(original));
}
