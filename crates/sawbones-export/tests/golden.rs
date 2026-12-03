//! Checks the committed golden vectors in `tests/golden/vectors.txt`.
//!
//! The file was produced by an independent implementation of the format, so a
//! shared mistake in the Rust encoder and in a Rust-made expectation cannot
//! hide. All values are synthetic.

use sawbones_export::entry::{
    tier_code, tier_from_code, time_source_code, time_source_from_code, transport_code,
    transport_from_code, unit_basis_code, unit_basis_from_code,
};
use sawbones_export::{
    entry_digest, idempotency_key, segment_digest, Digest, Entry, EntryParts, NodeId, TimeQuality,
};
use sawbones_reading::UtcNanos;

const VECTORS: &str = include_str!("golden/vectors.txt");

struct Block {
    kind: String,
    name: String,
    pairs: Vec<(String, String)>,
}

impl Block {
    fn get(&self, key: &str) -> &str {
        self.pairs
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
            .unwrap_or_else(|| panic!("{}: no {key}", self.name))
    }
}

fn blocks() -> Vec<Block> {
    let mut out: Vec<Block> = Vec::new();
    for line in VECTORS.lines() {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(head) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            let (kind, name) = head.split_once(' ').unwrap();
            out.push(Block {
                kind: kind.to_owned(),
                name: name.to_owned(),
                pairs: Vec::new(),
            });
        } else {
            let (k, v) = line.split_once('=').unwrap();
            out.last_mut()
                .unwrap()
                .pairs
                .push((k.to_owned(), v.to_owned()));
        }
    }
    out
}

fn unhex(s: &str) -> Vec<u8> {
    assert_eq!(s.len() % 2, 0);
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

fn opt<T: std::str::FromStr>(s: &str) -> Option<T>
where
    T::Err: std::fmt::Debug,
{
    (s != "none").then(|| s.parse().unwrap())
}

fn parts(b: &Block) -> EntryParts {
    let node: [u8; 16] = unhex(b.get("node")).try_into().unwrap();
    let code = |k: &str| -> u8 { b.get(k).parse().unwrap() };
    let unit = b.get("unit");
    EntryParts {
        node: NodeId::from_bytes(node),
        seq: b.get("seq").parse().unwrap(),
        t_rx: UtcNanos::from_unix_nanos(b.get("t_rx").parse().unwrap()),
        t_dev: opt::<i64>(b.get("t_dev")).map(UtcNanos::from_unix_nanos),
        tq: TimeQuality::from_code(code("tq")).unwrap(),
        t_unc_ms: opt(b.get("unc")),
        tsrc: time_source_from_code(code("tsrc")).unwrap(),
        held: match code("flags") {
            0 => false,
            1 => true,
            other => panic!("flags {other}"),
        },
        tier: tier_from_code(code("tier")).unwrap(),
        ub: unit_basis_from_code(code("ub")).unwrap(),
        tr: transport_from_code(code("tr")).unwrap(),
        src: b.get("src").to_owned(),
        qty: b.get("qty").to_owned(),
        val: b.get("val").to_owned(),
        unit: (!unit.is_empty()).then(|| unit.to_owned()),
    }
}

#[test]
fn every_entry_vector_encodes_decodes_and_hashes_to_the_committed_values() {
    let mut seen = 0;
    for b in blocks().iter().filter(|b| b.kind == "entry") {
        seen += 1;
        let expected = unhex(b.get("bytes"));
        assert_eq!(expected.len().to_string(), b.get("len"), "{}", b.name);

        let entry = Entry::new(parts(b)).unwrap();
        assert_eq!(entry.encode(), expected, "{}: encode", b.name);
        assert_eq!(entry.encoded_len(), expected.len(), "{}", b.name);

        let decoded = Entry::decode(&expected).unwrap();
        assert_eq!(decoded, entry, "{}: decode", b.name);
        assert_eq!(decoded.encode(), expected, "{}: re-encode", b.name);

        let key = idempotency_key(entry.node(), entry.seq());
        assert_eq!(key.to_hex(), b.get("key"), "{}: key", b.name);
        let digest = entry_digest(&expected);
        assert_eq!(digest.to_hex(), b.get("digest"), "{}: digest", b.name);
        assert_ne!(key, digest);
    }
    assert_eq!(seen, 8);
}

#[test]
fn the_documents_example_is_83_bytes() {
    let b = blocks()
        .into_iter()
        .find(|b| b.name == "doc_example")
        .unwrap();
    let entry = Entry::new(parts(&b)).unwrap();
    assert_eq!(entry.src(), "xdm1241/dcv");
    assert_eq!(entry.qty(), "voltage_dc");
    assert_eq!(entry.val(), "3.3012");
    assert_eq!(entry.unit(), Some("V"));
    assert_eq!(entry.encode().len(), 83);
}

#[test]
fn the_size_bounds_in_the_document_hold() {
    let all = blocks();
    let sizes: Vec<usize> = all
        .iter()
        .filter(|b| b.kind == "entry")
        .map(|b| unhex(b.get("bytes")).len())
        .collect();
    assert_eq!(*sizes.iter().max().unwrap(), 263);
    assert_eq!(sawbones_export::MAX_ENTRY_BYTES, 263);
    assert_eq!(sawbones_export::FIXED_BYTES, 51);
    // 51 fixed + 4 length bytes + 3 one-byte strings is the true minimum.
    assert_eq!(sawbones_export::MIN_ENTRY_BYTES, 58);
}

#[test]
fn the_segment_vector_is_whole_records_and_its_digest_matches() {
    let all = blocks();
    let seg = all.iter().find(|b| b.kind == "segment").unwrap();
    let bytes = unhex(seg.get("bytes"));
    assert_eq!(segment_digest(&bytes).to_hex(), seg.get("digest"));
    assert_eq!(
        Digest::from_hex(seg.get("digest")).unwrap(),
        segment_digest(&bytes)
    );

    let mut at = 0;
    for name in seg.get("entries").split(',') {
        let entry_block = all.iter().find(|b| b.name == name).unwrap();
        let want = unhex(entry_block.get("bytes"));
        let len = usize::from(u16::from_be_bytes([bytes[at], bytes[at + 1]]));
        assert_eq!(len, want.len());
        assert_eq!(&bytes[at + 2..at + 2 + len], want.as_slice());
        at += 2 + len;
    }
    assert_eq!(at, bytes.len());
}

#[test]
fn the_code_tables_match_the_document() {
    use sawbones_instrument::TimeSource;
    use sawbones_reading::{Transport, Trust, UnitBasis};
    assert_eq!(time_source_code(TimeSource::Unknown), 0);
    assert_eq!(time_source_code(TimeSource::RealTimeClock), 1);
    assert_eq!(time_source_code(TimeSource::NetworkTime), 2);
    assert_eq!(time_source_code(TimeSource::Gnss), 3);
    assert_eq!(tier_code(Trust::Unverified), 0);
    assert_eq!(tier_code(Trust::AgentInferred), 1);
    assert_eq!(tier_code(Trust::Documented), 2);
    assert_eq!(tier_code(Trust::OperatorAttested), 3);
    assert_eq!(tier_code(Trust::Measured), 4);
    assert_eq!(unit_basis_code(UnitBasis::Unknown), 0);
    assert_eq!(unit_basis_code(UnitBasis::InferredFromName), 1);
    assert_eq!(unit_basis_code(UnitBasis::DeclaredBySource), 2);
    for (t, c) in [
        (Transport::Mqtt, 0u8),
        (Transport::Serial, 1),
        (Transport::Sysfs, 2),
        (Transport::Ble, 3),
        (Transport::Http, 4),
        (Transport::Command, 5),
    ] {
        assert_eq!(transport_code(t), Some(c));
        assert_eq!(transport_from_code(c), Some(t));
    }
    assert_eq!(transport_from_code(6), None);
    assert_eq!(tier_from_code(5), None);
    assert_eq!(time_source_from_code(4), None);
    assert_eq!(unit_basis_from_code(3), None);
    assert_eq!(TimeQuality::from_code(3), None);
}
