use bedrock_leveldb::{
    Db, LevelDbOpenOptions, ReadOptions, ReadStrategy, ScanMode, ValueRef, VisitorControl,
    WriteBatch, WriteOptions,
};
use bytes::Bytes;
use std::cmp::Ordering;
use std::io::Write;
use std::path::Path;

const VALUE_TYPE_DELETION: u8 = 0;
const VALUE_TYPE_VALUE: u8 = 1;
const LEVELDB_TABLE_MAGIC: u64 = 0xdb47_7524_8b80_fb57;
const FULL_RECORD: u8 = 1;
#[cfg(feature = "zlib")]
const COMPRESSION_ZLIB: u8 = 2;
#[cfg(feature = "zlib")]
const COMPRESSION_DEFLATE: u8 = 4;

#[derive(Clone)]
struct NativeEntry {
    user_key: Vec<u8>,
    sequence: u64,
    value: Option<Vec<u8>>,
}

struct TableMeta {
    number: u64,
    file_size: u64,
    smallest: Vec<u8>,
    largest: Vec<u8>,
}

#[test]
fn native_table_point_prefix_and_deletion_records_are_read() {
    let temp = tempfile::tempdir().expect("tempdir");
    let entries = vec![
        NativeEntry::value(b"alpha", 3, b"one"),
        NativeEntry::delete(b"gone", 5),
        NativeEntry::value(b"gone", 4, b"old"),
        NativeEntry::value(b"player_1", 3, b"steve"),
        NativeEntry::value(b"player_2", 3, b"alex"),
    ];
    let meta = write_native_table(temp.path(), 3, &entries).expect("write table");
    write_native_manifest(temp.path(), &[meta], 2).expect("write manifest");

    let db = open_native_read_only(temp.path());

    assert_eq!(
        db.get(b"alpha").expect("get alpha"),
        Some(Bytes::from_static(b"one"))
    );
    assert_eq!(db.get(b"gone").expect("get gone"), None);
    let batch_values = db
        .get_many_owned(
            vec![
                Bytes::from_static(b"aardvark"),
                Bytes::from_static(b"gone"),
                Bytes::from_static(b"alpha"),
            ],
            ReadOptions::default(),
        )
        .expect("get many with tombstone");
    assert_eq!(
        batch_values,
        vec![None, None, Some(Bytes::from_static(b"one"))]
    );

    let mut prefix_values = Vec::new();
    db.for_each_prefix(b"player_", ReadOptions::default(), |key, value| {
        prefix_values.push((Bytes::copy_from_slice(key), value.clone()));
        Ok(VisitorControl::Continue)
    })
    .expect("prefix");
    prefix_values.sort();
    assert_eq!(
        prefix_values,
        vec![
            (
                Bytes::from_static(b"player_1"),
                Bytes::from_static(b"steve")
            ),
            (Bytes::from_static(b"player_2"), Bytes::from_static(b"alex")),
        ]
    );

    let mut keys = Vec::new();
    db.for_each_key(ReadOptions::default(), |key| {
        keys.push(Bytes::copy_from_slice(key));
        Ok(VisitorControl::Continue)
    })
    .expect("keys");
    assert!(!keys.iter().any(|key| key.as_ref() == b"gone"));
}


#[test]
fn exact_read_window_preserves_latest_values_and_bounded_payload_ownership() {
    use bedrock_leveldb::{CachePolicy, CompressionPolicy};

    let policies = [
        CompressionPolicy::None,
        #[cfg(feature = "snappy")]
        CompressionPolicy::Snappy,
        #[cfg(feature = "zlib")]
        CompressionPolicy::Zlib,
        #[cfg(feature = "zlib")]
        CompressionPolicy::RawDeflate,
    ];
    for compression_policy in policies {
        let path = tempfile::tempdir().unwrap();
        let writer = Db::open(path.path(), LevelDbOpenOptions {
            compression_policy,
            write_buffer_size: 0,
            ..LevelDbOpenOptions::default()
        }).unwrap();
        assert!(writer.exact_read_window(8192).is_none());
        let old = Bytes::from(vec![b'o'; 4096]);
        let new = Bytes::from(vec![b'n'; 4096]);
        writer.put(b"gone".as_slice(), old.clone(), WriteOptions::default()).unwrap();
        writer.put(b"alpha".as_slice(), old, WriteOptions::default()).unwrap();
        writer.flush().unwrap();

        writer.delete(b"gone".as_slice(), WriteOptions::default()).unwrap();
        writer.put(b"alpha".as_slice(), new.clone(), WriteOptions::default()).unwrap();
        writer.put(b"beta".as_slice(), b"note".as_slice(), WriteOptions::default()).unwrap();
        writer.flush().unwrap();
        drop(writer);

        let db = open_native_read_only(path.path());
        let keys = [b"beta".as_slice(), b"gone", b"alpha", b"beta", b"missing"]
            .map(Bytes::from_static);
        let expected = vec![
            Some(Bytes::from_static(b"note")), None, Some(new),
            Some(Bytes::from_static(b"note")), None,
        ];
        let reserve = 8 * 1024 * 1024;
        let mut a = db.exact_read_window(reserve).unwrap();
        let b = db.exact_read_window(reserve).unwrap();
        let c = db.exact_read_window(reserve).unwrap();
        assert!(db.exact_read_window(1).is_none());
        assert_eq!(a.get_many_owned(keys.clone(), ReadOptions::default()).unwrap(), expected);
        let returned = a.get_many_owned(keys.clone(), ReadOptions::default()).unwrap();
        assert!(a.reused_blocks() > 0, "{compression_policy:?}");
        let hit_count = a.reused_blocks();
        assert_eq!(a.get_many_owned(keys.clone(), ReadOptions {
            cache_policy: CachePolicy::Bypass,
            ..ReadOptions::default()
        }).unwrap(), expected);
        assert_eq!(a.reused_blocks(), hit_count);
        a.reset();
        assert_eq!(a.reused_blocks(), 0);
        drop(a);
        drop(b);
        drop(c);
        assert!(db.exact_read_window(reserve).is_some());
        assert_eq!(returned, expected, "reset does not invalidate returned payload");
    }
}

#[test]
fn exact_read_window_does_not_substitute_unchecked_blocks_for_verified_reads() {
    use bedrock_leveldb::{ChecksumMode, ErrorKind};

    let path = tempfile::tempdir().unwrap();
    let entry = NativeEntry::value(b"alpha", 3, b"one");
    let payload = block(&[(entry.internal_key(), b"one".to_vec())]);
    let meta = write_native_table(path.path(), 3, &[entry]).unwrap();
    write_native_manifest(path.path(), &[meta], 2).unwrap();
    let file = path.path().join("000003.ldb");
    let mut damaged = std::fs::read(&file).unwrap();
    // A deliberately bad checksum on this test's own table, not corrupt data.
    damaged[payload.len() + 1] ^= 1;
    std::fs::write(file, damaged).unwrap();

    let db = open_native_read_only(path.path());
    let mut window = db.exact_read_window(8192).unwrap();
    let keys = [Bytes::from_static(b"alpha")];
    let unchecked = ReadOptions { checksum: ChecksumMode::Skip, ..ReadOptions::default() };
    let checked = ReadOptions { checksum: ChecksumMode::Verify, ..ReadOptions::default() };
    for _ in 0..2 {
        assert_eq!(
            window.get_many_owned(keys.clone(), unchecked.clone()).unwrap(),
            [Some(Bytes::from_static(b"one"))],
        );
    }
    assert_eq!(window.reused_blocks(), 1);
    assert_eq!(window.get_many_owned(keys, checked).unwrap_err().kind(), ErrorKind::Corruption);
}

#[test]
fn newer_table_tombstone_hides_value_from_older_table() {
    let temp = tempfile::tempdir().expect("tempdir");
    let old_table = write_native_table(
        temp.path(),
        3,
        &[NativeEntry::value(b"removed", 4, b"old-value")],
    )
    .expect("write old table");
    let new_table = write_native_table(temp.path(), 4, &[NativeEntry::delete(b"removed", 5)])
        .expect("write tombstone table");
    write_native_manifest(temp.path(), &[old_table, new_table], 2).expect("write manifest");

    let db = open_native_read_only(temp.path());

    assert_eq!(db.get(b"removed").expect("point get"), None);
    assert_eq!(
        db.get_many_owned(vec![Bytes::from_static(b"removed")], ReadOptions::default(),)
            .expect("batch get"),
        vec![None]
    );
    let mut scanned = Vec::new();
    db.for_each_entry(ReadOptions::default(), |key, value| {
        scanned.push((Bytes::copy_from_slice(key), value.clone()));
        Ok(VisitorControl::Continue)
    })
    .expect("scan entries");
    assert!(scanned.iter().all(|(key, _)| key.as_ref() != b"removed"));
    assert_eq!(db.snapshot().expect("snapshot").get(b"removed"), None);
}

#[test]
fn recovery_replays_previous_log_and_continues_manifest_sequence() {
    let temp = tempfile::tempdir().expect("tempdir");
    write_native_manifest_with_recovery_metadata(temp.path(), &[], 7, 6, 4)
        .expect("write manifest");
    let mut previous_batch = WriteBatch::new();
    previous_batch.set_sequence(5);
    previous_batch.put(b"from-prev".as_slice(), b"previous".as_slice());
    let mut current_batch = WriteBatch::new();
    current_batch.set_sequence(6);
    current_batch.put(b"from-current".as_slice(), b"current".as_slice());
    write_batch_log(temp.path(), 6, &previous_batch).expect("write previous WAL");
    write_batch_log(temp.path(), 7, &current_batch).expect("write current WAL");

    let db = Db::open(temp.path(), LevelDbOpenOptions::default()).expect("open recovered database");

    assert_eq!(
        db.get(b"from-prev").expect("read previous WAL"),
        Some(Bytes::from_static(b"previous"))
    );
    assert_eq!(
        db.get(b"from-current").expect("read current WAL"),
        Some(Bytes::from_static(b"current"))
    );
    assert_eq!(db.snapshot().expect("snapshot").sequence(), 6);
    db.put(
        b"after-recovery".as_slice(),
        b"next".as_slice(),
        WriteOptions::default(),
    )
    .expect("write after recovery");
    assert_eq!(db.snapshot().expect("snapshot after write").sequence(), 7);
}

#[test]
fn repair_applies_table_files_in_file_number_order() {
    let temp = tempfile::tempdir().expect("tempdir");
    let newer = write_native_table(
        temp.path(),
        11,
        &[
            NativeEntry::value(b"shared", 11, b"newer"),
            NativeEntry::delete(b"removed", 12),
        ],
    )
    .expect("write newer table");
    let older = write_native_table(
        temp.path(),
        3,
        &[
            NativeEntry::value(b"shared", 3, b"older"),
            NativeEntry::value(b"removed", 4, b"must-stay-deleted"),
        ],
    )
    .expect("write older table");
    write_native_manifest_with_recovery_metadata(temp.path(), &[older, newer], 13, 0, 12)
        .expect("write active manifest");

    Db::repair(temp.path(), LevelDbOpenOptions::default()).expect("repair database");
    let db = Db::open(temp.path(), LevelDbOpenOptions::default()).expect("open repaired database");

    assert_eq!(
        db.get(b"shared").expect("read repaired value"),
        Some(Bytes::from_static(b"newer"))
    );
    assert_eq!(db.get(b"removed").expect("read repaired tombstone"), None);
    assert_eq!(db.snapshot().expect("repair snapshot").sequence(), 12);
    db.put(
        b"after-repair".as_slice(),
        b"next".as_slice(),
        WriteOptions::default(),
    )
    .expect("write after repair");
    assert_eq!(db.snapshot().expect("post-repair snapshot").sequence(), 13);
}

#[test]
fn native_uncompressed_prefix_ref_returns_borrowed_values() {
    let temp = tempfile::tempdir().expect("tempdir");
    let entries = vec![
        NativeEntry::value(b"player_1", 3, b"steve"),
        NativeEntry::value(b"player_2", 3, b"alex"),
    ];
    let meta = write_native_table(temp.path(), 3, &entries).expect("write table");
    write_native_manifest(temp.path(), &[meta], 2).expect("write manifest");

    let db = open_native_read_only(temp.path());
    let mut borrowed = 0usize;
    let mut values = Vec::new();
    db.for_each_prefix_ref(
        b"player_",
        ReadOptions {
            read_strategy: ReadStrategy::Borrowed,
            scan_mode: ScanMode::Sequential,
            ..ReadOptions::default()
        },
        |entry| {
            if matches!(entry.value, ValueRef::Borrowed(_)) {
                borrowed = borrowed.saturating_add(1);
            }
            values.push(Bytes::copy_from_slice(entry.value.as_bytes()));
            Ok(VisitorControl::Continue)
        },
    )
    .expect("prefix ref");

    values.sort();
    assert_eq!(
        values,
        vec![Bytes::from_static(b"alex"), Bytes::from_static(b"steve")]
    );
    assert_eq!(borrowed, 2);
}

#[test]
fn native_manifest_ranges_skip_unrelated_newer_corrupt_tables() {
    let temp = tempfile::tempdir().expect("tempdir");
    let good_entries = vec![NativeEntry::value(b"target", 7, b"value")];
    let good_meta = write_native_table(temp.path(), 3, &good_entries).expect("write table");

    std::fs::write(temp.path().join("000004.ldb"), b"not a leveldb table").expect("corrupt table");
    let corrupt_meta = TableMeta {
        number: 4,
        file_size: 19,
        smallest: internal_key(b"zzz", 1, VALUE_TYPE_VALUE),
        largest: internal_key(b"zzz", 1, VALUE_TYPE_VALUE),
    };
    write_native_manifest(temp.path(), &[good_meta, corrupt_meta], 2).expect("write manifest");

    let db = open_native_read_only(temp.path());
    assert_eq!(
        db.get(b"target").expect("get"),
        Some(Bytes::from_static(b"value"))
    );
}

#[cfg(feature = "zlib")]
#[test]
fn native_compressed_tables_get_many_preserves_requested_order() {
    let temp = tempfile::tempdir().expect("tempdir");
    let large_key = Bytes::from_static(b"large-value");
    let medium_key = Bytes::from_static(b"medium-value");
    let small_key = Bytes::from_static(b"small-value");
    let large_value = vec![7_u8; 83_200];
    let mut medium_value = vec![0_u8; 10_241];
    medium_value[0] = 2;
    medium_value[1 + 1_125] = 99;
    let small_value = b"small-native".to_vec();

    let zlib_meta = write_native_table_compressed_data(
        temp.path(),
        3,
        &[NativeEntry::value(&large_key, 7, &large_value)],
        COMPRESSION_ZLIB,
    )
    .expect("write zlib table");
    let deflate_meta = write_native_table_compressed_data(
        temp.path(),
        4,
        &[
            NativeEntry::value(&medium_key, 7, &medium_value),
            NativeEntry::value(&small_key, 7, &small_value),
        ],
        COMPRESSION_DEFLATE,
    )
    .expect("write deflate table");
    write_native_manifest(temp.path(), &[zlib_meta, deflate_meta], 2).expect("write manifest");

    let db = open_native_read_only(temp.path());
    let values = db
        .get_many_owned(
            vec![
                Bytes::from_static(b"missing"),
                large_key.clone(),
                medium_key,
                small_key,
                large_key,
            ],
            ReadOptions::default(),
        )
        .expect("get many");

    assert!(values[0].is_none());
    assert_eq!(values[1], Some(Bytes::from(large_value.clone())));
    assert_eq!(values[2], Some(Bytes::from(medium_value)));
    assert_eq!(values[3], Some(Bytes::from(small_value)));
    assert_eq!(values[4], Some(Bytes::from(large_value)));
}

#[cfg(feature = "zlib")]
#[test]
fn parallel_key_scans_preserve_latest_visibility_and_value_lengths() {
    let temp = tempfile::tempdir().expect("tempdir");
    let huge = vec![4_u8; 150_001];
    let old = write_native_table_compressed_data(
        temp.path(),
        3,
        &[
            NativeEntry::value(b"prefix-a", 1, &huge),
            NativeEntry::value(b"prefix-b", 2, &huge),
            NativeEntry::value(b"prefix-c", 3, b""),
        ],
        COMPRESSION_DEFLATE,
    )
    .expect("old raw-deflate table");
    let new = write_native_table_compressed_data(
        temp.path(),
        4,
        &[
            NativeEntry::value(b"prefix-a", 4, b"new"),
            NativeEntry::delete(b"prefix-b", 5),
            NativeEntry::value(b"prefix-d", 6, &huge),
        ],
        COMPRESSION_ZLIB,
    )
    .expect("new zlib table");
    let plain = write_native_table(
        temp.path(),
        5,
        &[
            NativeEntry::value(b"prefix-e", 7, b"plain"),
            NativeEntry::value(b"z", 8, b"other"),
        ],
    )
    .expect("uncompressed table");
    write_native_manifest(temp.path(), &[old, new, plain], 2).expect("write manifest");
    let db = open_native_read_only(temp.path());
    let native = ReadOptions {
        scan_mode: ScanMode::ParallelTables,
        ..ReadOptions::default()
    };
    let mut keys = Vec::new();
    let scanned = db
        .for_each_key(native.clone(), |key| {
            keys.push(key.to_vec());
            Ok(VisitorControl::Continue)
        })
        .expect("keys");
    let mut entries = Vec::new();
    let expected = db
        .for_each_entry_borrowed(native.clone(), |key, value| {
            entries.push((key.to_vec(), value.len()));
            Ok(VisitorControl::Continue)
        })
        .expect("entries");
    assert_eq!(
        keys,
        entries
            .iter()
            .map(|(key, _)| key.clone())
            .collect::<Vec<_>>()
    );
    assert_eq!(
        keys,
        [
            b"prefix-a".as_slice(),
            b"prefix-c",
            b"prefix-d",
            b"prefix-e",
            b"z"
        ]
    );
    assert_eq!(scanned.visited, expected.visited);
    assert_eq!(scanned.bytes_read, huge.len() + 3 + 5 + 5);
    assert_eq!(scanned.bytes_read, expected.bytes_read);
    let (partitions, found) = db
        .scan_keys_partitioned(native.clone(), Vec::new, |keys, key| {
            keys.push(key.to_vec());
            Ok(VisitorControl::Continue)
        })
        .expect("partitioned");
    let mut found = found.into_iter().flatten().collect::<Vec<_>>();
    found.sort();
    assert_eq!(found, keys);
    assert_eq!(partitions.bytes_read, scanned.bytes_read);
    let stop = db
        .for_each_prefix_key(b"prefix-", native, |_| Ok(VisitorControl::Stop))
        .expect("stopping prefix scan");
    assert!(stop.stopped);
    assert_eq!((stop.visited, stop.bytes_read), (1, 3));
}

impl NativeEntry {
    fn value(key: &[u8], sequence: u64, value: &[u8]) -> Self {
        Self {
            user_key: key.to_vec(),
            sequence,
            value: Some(value.to_vec()),
        }
    }

    fn delete(key: &[u8], sequence: u64) -> Self {
        Self {
            user_key: key.to_vec(),
            sequence,
            value: None,
        }
    }

    fn internal_key(&self) -> Vec<u8> {
        internal_key(
            &self.user_key,
            self.sequence,
            if self.value.is_some() {
                VALUE_TYPE_VALUE
            } else {
                VALUE_TYPE_DELETION
            },
        )
    }
}

fn open_native_read_only(path: &Path) -> Db {
    Db::open(
        path,
        LevelDbOpenOptions {
            read_only: true,
            create_if_missing: false,
            ..LevelDbOpenOptions::default()
        },
    )
    .expect("open native")
}

fn write_native_table(
    root: &Path,
    number: u64,
    entries: &[NativeEntry],
) -> std::io::Result<TableMeta> {
    let mut internal_entries = entries
        .iter()
        .map(|entry| {
            (
                entry.internal_key(),
                entry.value.clone().unwrap_or_default(),
            )
        })
        .collect::<Vec<_>>();
    internal_entries.sort_by(|left, right| compare_internal_keys(&left.0, &right.0));

    let smallest = internal_entries
        .first()
        .expect("native table needs entries")
        .0
        .clone();
    let largest = internal_entries
        .last()
        .expect("native table needs entries")
        .0
        .clone();

    let data_block = block(&internal_entries);
    let index_offset = u64::try_from(data_block.len() + 5).expect("small fixture");
    let mut index_value = Vec::new();
    put_varint64(0, &mut index_value);
    put_varint64(
        u64::try_from(data_block.len()).expect("small fixture"),
        &mut index_value,
    );
    let index_block = block(&[(largest.clone(), index_value)]);

    let mut table = Vec::new();
    table.extend_from_slice(&data_block);
    push_block_trailer(&mut table, &data_block);
    table.extend_from_slice(&index_block);
    push_block_trailer(&mut table, &index_block);
    push_footer(
        &mut table,
        index_offset,
        u64::try_from(index_block.len()).expect("small fixture"),
    );

    let path = root.join(format!("{number:06}.ldb"));
    std::fs::write(path, &table)?;

    Ok(TableMeta {
        number,
        file_size: u64::try_from(table.len()).expect("small fixture"),
        smallest,
        largest,
    })
}

#[cfg(feature = "zlib")]
fn write_native_table_compressed_data(
    root: &Path,
    number: u64,
    entries: &[NativeEntry],
    data_compression: u8,
) -> std::io::Result<TableMeta> {
    let mut internal_entries = entries
        .iter()
        .map(|entry| {
            (
                entry.internal_key(),
                entry.value.clone().unwrap_or_default(),
            )
        })
        .collect::<Vec<_>>();
    internal_entries.sort_by(|left, right| compare_internal_keys(&left.0, &right.0));

    let smallest = internal_entries
        .first()
        .expect("native table needs entries")
        .0
        .clone();
    let largest = internal_entries
        .last()
        .expect("native table needs entries")
        .0
        .clone();

    let data_block = block(&internal_entries);
    let encoded_data_block = compress_native_block(&data_block, data_compression)?;
    let index_offset = u64::try_from(encoded_data_block.len() + 5).expect("small fixture");
    let mut index_value = Vec::new();
    put_varint64(0, &mut index_value);
    put_varint64(
        u64::try_from(encoded_data_block.len()).expect("small fixture"),
        &mut index_value,
    );
    let index_block = block(&[(largest.clone(), index_value)]);

    let mut table = Vec::new();
    table.extend_from_slice(&encoded_data_block);
    push_block_trailer_with_compression(&mut table, &encoded_data_block, data_compression);
    table.extend_from_slice(&index_block);
    push_block_trailer(&mut table, &index_block);
    push_footer(
        &mut table,
        index_offset,
        u64::try_from(index_block.len()).expect("small fixture"),
    );

    let path = root.join(format!("{number:06}.ldb"));
    std::fs::write(path, &table)?;

    Ok(TableMeta {
        number,
        file_size: u64::try_from(table.len()).expect("small fixture"),
        smallest,
        largest,
    })
}

fn write_native_manifest(
    root: &Path,
    tables: &[TableMeta],
    log_number: u64,
) -> std::io::Result<()> {
    write_native_manifest_with_recovery_metadata(root, tables, log_number, 0, 1000)
}

fn write_native_manifest_with_recovery_metadata(
    root: &Path,
    tables: &[TableMeta],
    log_number: u64,
    prev_log_number: u64,
    last_sequence: u64,
) -> std::io::Result<()> {
    let mut edit = Vec::new();
    put_varint32(1, &mut edit);
    put_length_prefixed_slice(b"leveldb.BytewiseComparator", &mut edit);
    put_varint32(2, &mut edit);
    put_varint64(log_number, &mut edit);
    put_varint32(3, &mut edit);
    put_varint64(100, &mut edit);
    put_varint32(4, &mut edit);
    put_varint64(last_sequence, &mut edit);
    if prev_log_number != 0 {
        put_varint32(9, &mut edit);
        put_varint64(prev_log_number, &mut edit);
    }
    for table in tables {
        put_varint32(7, &mut edit);
        put_varint32(0, &mut edit);
        put_varint64(table.number, &mut edit);
        put_varint64(table.file_size, &mut edit);
        put_length_prefixed_slice(&table.smallest, &mut edit);
        put_length_prefixed_slice(&table.largest, &mut edit);
    }

    let manifest_name = "MANIFEST-000001";
    let mut manifest = std::fs::File::create(root.join(manifest_name))?;
    write_log_record(&mut manifest, &edit)?;
    std::fs::write(root.join("CURRENT"), format!("{manifest_name}\n"))?;
    Ok(())
}

fn write_batch_log(root: &Path, number: u64, batch: &WriteBatch) -> std::io::Result<()> {
    let mut log = std::fs::File::create(root.join(format!("{number:06}.log")))?;
    let encoded = batch
        .encode()
        .map_err(|error| std::io::Error::other(error.to_string()))?;
    write_log_record(&mut log, &encoded)
}

fn block(entries: &[(Vec<u8>, Vec<u8>)]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut restarts = Vec::with_capacity(entries.len());
    for (key, value) in entries {
        restarts.push(u32::try_from(out.len()).expect("small block"));
        put_varint32(0, &mut out);
        put_varint32(u32::try_from(key.len()).expect("small key"), &mut out);
        put_varint32(u32::try_from(value.len()).expect("small value"), &mut out);
        out.extend_from_slice(key);
        out.extend_from_slice(value);
    }
    for restart in &restarts {
        out.extend_from_slice(&restart.to_le_bytes());
    }
    out.extend_from_slice(
        &u32::try_from(restarts.len())
            .expect("small restart count")
            .to_le_bytes(),
    );
    out
}

fn push_block_trailer(out: &mut Vec<u8>, payload: &[u8]) {
    push_block_trailer_with_compression(out, payload, 0);
}

fn push_block_trailer_with_compression(out: &mut Vec<u8>, payload: &[u8], compression: u8) {
    out.push(compression);
    let checksum = masked_crc32c(&[payload, &[compression]]);
    out.extend_from_slice(&checksum.to_le_bytes());
}

#[cfg(feature = "zlib")]
fn compress_native_block(payload: &[u8], compression: u8) -> std::io::Result<Vec<u8>> {
    match compression {
        COMPRESSION_ZLIB => {
            let mut encoder =
                flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
            encoder.write_all(payload)?;
            encoder.finish()
        }
        COMPRESSION_DEFLATE => {
            let mut encoder =
                flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::fast());
            encoder.write_all(payload)?;
            encoder.finish()
        }
        other => panic!("unsupported compressed test tag {other}"),
    }
}

fn push_footer(out: &mut Vec<u8>, index_offset: u64, index_size: u64) {
    let mut handles = Vec::new();
    put_varint64(0, &mut handles);
    put_varint64(0, &mut handles);
    put_varint64(index_offset, &mut handles);
    put_varint64(index_size, &mut handles);
    handles.resize(40, 0);
    out.extend_from_slice(&handles);
    out.extend_from_slice(&LEVELDB_TABLE_MAGIC.to_le_bytes());
}

fn write_log_record(file: &mut std::fs::File, payload: &[u8]) -> std::io::Result<()> {
    let checksum = masked_crc32c(&[&[FULL_RECORD], payload]);
    file.write_all(&checksum.to_le_bytes())?;
    file.write_all(
        &u16::try_from(payload.len())
            .expect("small manifest record")
            .to_le_bytes(),
    )?;
    file.write_all(&[FULL_RECORD])?;
    file.write_all(payload)
}

fn internal_key(user_key: &[u8], sequence: u64, value_type: u8) -> Vec<u8> {
    let mut key = user_key.to_vec();
    key.extend_from_slice(&((sequence << 8) | u64::from(value_type)).to_le_bytes());
    key
}

fn compare_internal_keys(left: &[u8], right: &[u8]) -> Ordering {
    let (left_user, left_tag) = split_internal_key(left);
    let (right_user, right_tag) = split_internal_key(right);
    left_user
        .cmp(right_user)
        .then_with(|| right_tag.cmp(&left_tag))
}

fn split_internal_key(key: &[u8]) -> (&[u8], u64) {
    let split = key.len().checked_sub(8).expect("internal key trailer");
    let mut tag = [0; 8];
    tag.copy_from_slice(&key[split..]);
    (&key[..split], u64::from_le_bytes(tag))
}

fn put_length_prefixed_slice(value: &[u8], out: &mut Vec<u8>) {
    put_varint32(u32::try_from(value.len()).expect("small slice"), out);
    out.extend_from_slice(value);
}

fn put_varint32(mut value: u32, out: &mut Vec<u8>) {
    while value >= 0x80 {
        out.push(u8::try_from(value & 0x7f).expect("masked varint32 byte") | 0x80);
        value >>= 7;
    }
    out.push(u8::try_from(value).expect("final varint32 byte"));
}

fn put_varint64(mut value: u64, out: &mut Vec<u8>) {
    while value >= 0x80 {
        out.push(u8::try_from(value & 0x7f).expect("masked varint64 byte") | 0x80);
        value >>= 7;
    }
    out.push(u8::try_from(value).expect("final varint64 byte"));
}

fn masked_crc32c(chunks: &[&[u8]]) -> u32 {
    let mut crc = !0_u32;
    for chunk in chunks {
        crc = update_crc32c(crc, chunk);
    }
    (!crc).rotate_right(15).wrapping_add(0xa282_ead8)
}

fn update_crc32c(mut crc: u32, bytes: &[u8]) -> u32 {
    for &byte in bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = 0_u32.wrapping_sub(crc & 1);
            crc = (crc >> 1) ^ (0x82f6_3b78 & mask);
        }
    }
    crc
}
