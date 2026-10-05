//! Differential tests against hickory-proto, a mature DNS implementation.
//!
//! Both parsers read the same bytes and each result is reduced to a neutral
//! description. The descriptions must match. hickory also has to read our
//! serialized output back as the same message.

mod common;

use common::Rng;
use crivo_proto::{Message, RData};
use hickory_proto::op::{Message as HMessage, MessageType};
use hickory_proto::rr::RData as HRData;

/// OPT (EDNS) pseudo-records: hickory moves them out of the additional
/// section into a dedicated `edns` field.
const OPT: u16 = 41;

fn labels<'a>(labels: impl Iterator<Item = &'a [u8]>) -> String {
    format!(
        "{:?}",
        labels.map(String::from_utf8_lossy).collect::<Vec<_>>()
    )
}

fn ours(m: &Message) -> Vec<String> {
    let h = &m.header;
    let mut out = vec![format!(
        "id={} qr={} op={} aa={} tc={} rd={} ra={} ad={} cd={} rcode={}",
        h.id,
        h.qr,
        h.opcode,
        h.aa,
        h.tc,
        h.rd,
        h.ra,
        h.z & 2 != 0,
        h.z & 1 != 0,
        h.rcode
    )];
    for q in &m.questions {
        out.push(format!(
            "Q {} {} {}",
            labels(q.name.labels().iter().map(Vec::as_slice)),
            q.qtype,
            q.qclass
        ));
    }
    let sections = [
        ("AN", &m.answers),
        ("NS", &m.authorities),
        ("AR", &m.additionals),
    ];
    for (section, records) in sections {
        for r in records
            .iter()
            .filter(|r| section != "AR" || r.data.rtype() != OPT)
        {
            let data = match &r.data {
                RData::A(ip) => ip.to_string(),
                RData::Aaaa(ip) => ip.to_string(),
                RData::Cname(n) | RData::Ns(n) | RData::Ptr(n) => {
                    labels(n.labels().iter().map(Vec::as_slice))
                }
                RData::Mx {
                    preference,
                    exchange,
                } => {
                    format!(
                        "{preference} {}",
                        labels(exchange.labels().iter().map(Vec::as_slice))
                    )
                }
                RData::Txt(strings) => format!("{strings:?}"),
                RData::Soa {
                    mname,
                    rname,
                    serial,
                    refresh,
                    retry,
                    expire,
                    minimum,
                } => format!(
                    "{} {} {serial} {refresh} {retry} {expire} {minimum}",
                    labels(mname.labels().iter().map(Vec::as_slice)),
                    labels(rname.labels().iter().map(Vec::as_slice)),
                ),
                RData::Unknown { .. } => "opaque".into(),
            };
            out.push(format!(
                "{section} {} {} {} {} {data}",
                labels(r.name.labels().iter().map(Vec::as_slice)),
                r.data.rtype(),
                r.class,
                r.ttl
            ));
        }
    }
    let opt = m.additionals.iter().find(|r| r.data.rtype() == OPT);
    out.push(format!("edns={:?}", opt.map(|r| r.class.max(512))));
    out
}

fn theirs(m: &HMessage) -> Vec<String> {
    let h = &m.metadata;
    let mut out = vec![format!(
        "id={} qr={} op={} aa={} tc={} rd={} ra={} ad={} cd={} rcode={}",
        h.id,
        h.message_type == MessageType::Response,
        u8::from(h.op_code),
        h.authoritative,
        h.truncation,
        h.recursion_desired,
        h.recursion_available,
        h.authentic_data,
        h.checking_disabled,
        h.response_code.low()
    )];
    for q in &m.queries {
        out.push(format!(
            "Q {} {} {}",
            labels(q.name.iter()),
            u16::from(q.query_type),
            u16::from(q.query_class)
        ));
    }
    let sections = [
        ("AN", &m.answers),
        ("NS", &m.authorities),
        ("AR", &m.additionals),
    ];
    for (section, records) in sections {
        for r in records {
            let rtype = u16::from(r.record_type());
            let data = match &r.data {
                HRData::A(a) => a.0.to_string(),
                HRData::AAAA(a) => a.0.to_string(),
                HRData::CNAME(n) => labels(n.0.iter()),
                HRData::NS(n) => labels(n.0.iter()),
                HRData::PTR(n) => labels(n.0.iter()),
                HRData::MX(mx) => format!("{} {}", mx.preference, labels(mx.exchange.iter())),
                HRData::TXT(txt) => format!(
                    "{:?}",
                    txt.txt_data.iter().map(|s| s.to_vec()).collect::<Vec<_>>()
                ),
                HRData::SOA(soa) => format!(
                    "{} {} {} {} {} {} {}",
                    labels(soa.mname.iter()),
                    labels(soa.rname.iter()),
                    soa.serial,
                    soa.refresh as u32,
                    soa.retry as u32,
                    soa.expire as u32,
                    soa.minimum
                ),
                _ => "opaque".into(),
            };
            out.push(format!(
                "{section} {} {rtype} {} {} {data}",
                labels(r.name.iter()),
                u16::from(r.dns_class),
                r.ttl
            ));
        }
    }
    out.push(format!(
        "edns={:?}",
        m.edns.as_ref().map(|e| e.max_payload())
    ));
    out
}

/// Asserts that both parsers agree on `bytes`, and that hickory reads our
/// re-serialization as the same message it read from `bytes`.
fn agree(bytes: &[u8], hickory: &HMessage) {
    let m =
        Message::parse(bytes).unwrap_or_else(|e| panic!("we rejected what hickory accepted: {e}"));
    assert_eq!(ours(&m), theirs(hickory));
    let reencoded =
        HMessage::from_vec(&m.to_bytes().unwrap()).expect("hickory rejected our output");
    assert_eq!(&reencoded, hickory);
}

/// Real wire messages, written by hand from RFC 1035 and dig captures.
const REAL: &[&[u8]] = &[
    // dig example.com A, with EDNS (payload 1232) and the AD bit.
    b"\x12\x34\x01\x20\x00\x01\x00\x00\x00\x00\x00\x01\
      \x07example\x03com\x00\x00\x01\x00\x01\
      \x00\x00\x29\x04\xd0\x00\x00\x00\x00\x00\x00",
    // CNAME + A response, compressed.
    b"\xab\xcd\x81\x80\x00\x01\x00\x02\x00\x00\x00\x00\
      \x03www\x07example\x03com\x00\x00\x01\x00\x01\
      \xc0\x0c\x00\x05\x00\x01\x00\x00\x0e\x10\x00\x02\xc0\x10\
      \xc0\x10\x00\x01\x00\x01\x00\x00\x01\x2c\x00\x04\x5d\xb8\xd8\x22",
    // NXDOMAIN with an SOA in the authority section.
    b"\x00\x07\x81\x83\x00\x01\x00\x00\x00\x01\x00\x00\
      \x04nope\x07example\x00\x00\x01\x00\x01\
      \xc0\x11\x00\x06\x00\x01\x00\x00\x03\x84\x00\x20\
      \x02ns\xc0\x11\x04root\xc0\x11\
      \x78\x92\x0b\x05\x00\x00\x1c\x20\x00\x00\x0e\x10\x00\x12\x75\x00\x00\x00\x01\x2c",
];

#[test]
fn real_messages_agree() {
    for bytes in REAL {
        let hickory = HMessage::from_vec(bytes).unwrap();
        agree(bytes, &hickory);
    }
}

#[test]
fn generated_messages_agree() {
    let mut rng = Rng::new(0xD1FF);
    let mut checked = 0;
    for _ in 0..10_000 {
        let bytes = common::message(&mut rng).to_bytes().unwrap();
        // hickory validates SRV and CAA contents; our random bytes there
        // are often not valid, which is fine for an opaque pass-through.
        if let Ok(hickory) = HMessage::from_vec(&bytes) {
            agree(&bytes, &hickory);
            checked += 1;
        }
    }
    assert!(checked > 2_000, "only {checked} messages were comparable");
}

#[test]
fn hickory_built_messages_agree() {
    use hickory_proto::op::{Edns, OpCode, Query};
    use hickory_proto::rr::rdata::{A, AAAA, CNAME, MX, TXT};
    use hickory_proto::rr::{Name, Record, RecordType};

    let n = |s: &str| Name::from_ascii(s).unwrap();
    let mut m = HMessage::new(0xBEEF, MessageType::Response, OpCode::Query);
    m.metadata.recursion_desired = true;
    m.metadata.recursion_available = true;
    m.add_query(Query::query(n("tracker.ads.example.net."), RecordType::A));
    m.add_answer(Record::from_rdata(
        n("tracker.ads.example.net."),
        60,
        HRData::CNAME(CNAME(n("cdn.example.net."))),
    ));
    m.add_answer(Record::from_rdata(
        n("cdn.example.net."),
        60,
        HRData::A(A("203.0.113.9".parse().unwrap())),
    ));
    m.add_answer(Record::from_rdata(
        n("cdn.example.net."),
        60,
        HRData::AAAA(AAAA("2001:db8::1".parse().unwrap())),
    ));
    m.add_answer(Record::from_rdata(
        n("example.net."),
        3600,
        HRData::MX(MX::new(10, n("mail.example.net."))),
    ));
    m.add_additional(Record::from_rdata(
        n("example.net."),
        3600,
        HRData::TXT(TXT::new(vec!["v=spf1 -all".into(), "second".into()])),
    ));
    let mut edns = Edns::new();
    edns.set_max_payload(4096);
    m.set_edns(edns);

    let bytes = m.to_vec().unwrap();
    agree(&bytes, &HMessage::from_vec(&bytes).unwrap());
}

#[test]
fn mutated_messages_agree_when_both_accept() {
    let mut rng = Rng::new(0xBAD);
    let mut both = 0;
    for _ in 0..30_000 {
        let mut bytes = common::message(&mut rng).to_bytes().unwrap();
        common::mutate(&mut rng, &mut bytes);
        let (Ok(m), Ok(h)) = (Message::parse(&bytes), HMessage::from_vec(&bytes)) else {
            continue;
        };
        assert_eq!(ours(&m), theirs(&h), "bytes: {bytes:02x?}");
        both += 1;
    }
    assert!(
        both > 500,
        "only {both} mutated messages were accepted by both"
    );
}
