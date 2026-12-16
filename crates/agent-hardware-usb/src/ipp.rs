//! The Internet Printing Protocol's wire format (RFC 8010), as a printer reads requests and
//! writes responses. It travels in HTTP/1.1 ([`agent_hardware_core::http`]), as a scanner's
//! eSCL ([`crate::escl`]) does.
//!
//! A request is a version, an operation id, a request id, attribute groups, and the document
//! data after the end-of-attributes tag (RFC 8010 §3.1). Attributes are a value tag, a name
//! and a value, each with a two-byte length; a further value of the same attribute has an
//! empty name (§3.1.5).

/// Delimiter tags (RFC 8010 §3.5.1).
pub const OPERATION_GROUP: u8 = 0x01;
pub const JOB_GROUP: u8 = 0x02;
pub const END_OF_ATTRIBUTES: u8 = 0x03;
pub const PRINTER_GROUP: u8 = 0x04;
pub const UNSUPPORTED_GROUP: u8 = 0x05;

/// Value tags (RFC 8010 §3.5.2).
pub const INTEGER: u8 = 0x21;
pub const BOOLEAN: u8 = 0x22;
pub const ENUM: u8 = 0x23;
pub const RESOLUTION: u8 = 0x32;
pub const RANGE: u8 = 0x33;
pub const BEGIN_COLLECTION: u8 = 0x34;
pub const END_COLLECTION: u8 = 0x37;
pub const TEXT: u8 = 0x41;
pub const NAME: u8 = 0x42;
pub const KEYWORD: u8 = 0x44;
pub const URI: u8 = 0x45;
pub const URI_SCHEME: u8 = 0x46;
pub const CHARSET: u8 = 0x47;
pub const LANGUAGE: u8 = 0x48;
pub const MIME: u8 = 0x49;
pub const MEMBER_NAME: u8 = 0x4A;

/// Status codes (RFC 8011 §5.4.15).
pub mod status {
    pub const OK: u16 = 0x0000;
    pub const OK_IGNORED: u16 = 0x0001;
    pub const BAD_REQUEST: u16 = 0x0400;
    pub const NOT_POSSIBLE: u16 = 0x0404;
    pub const NOT_FOUND: u16 = 0x0406;
    pub const TOO_LARGE: u16 = 0x0408;
    pub const FORMAT_NOT_SUPPORTED: u16 = 0x040A;
    pub const OPERATION_NOT_SUPPORTED: u16 = 0x0501;
    pub const VERSION_NOT_SUPPORTED: u16 = 0x0503;
}

/// One attribute as read: its value tag, name, and each value's bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attr {
    pub tag: u8,
    pub name: String,
    pub values: Vec<Vec<u8>>,
}

impl Attr {
    pub fn text(&self) -> Option<String> {
        self.values
            .first()
            .map(|v| String::from_utf8_lossy(v).into_owned())
    }

    pub fn texts(&self) -> Vec<String> {
        self.values
            .iter()
            .map(|v| String::from_utf8_lossy(v).into_owned())
            .collect()
    }

    /// An integer, enum or boolean value.
    pub fn int(&self) -> Option<i32> {
        let v = self.values.first()?;
        match v.len() {
            4 => Some(i32::from_be_bytes([v[0], v[1], v[2], v[3]])),
            1 => Some(i32::from(v[0])),
            _ => None,
        }
    }
}

/// A request: its header and attributes, by group.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub version: [u8; 2],
    pub operation: u16,
    pub request_id: u32,
    pub groups: Vec<(u8, Vec<Attr>)>,
}

impl Request {
    /// Parse a request; with it, the document data that follows its attributes.
    pub fn parse(b: &[u8]) -> Option<(Request, &[u8])> {
        let header = b.get(..8)?;
        let mut r = Request {
            version: [header[0], header[1]],
            operation: u16::from_be_bytes([header[2], header[3]]),
            request_id: u32::from_be_bytes([header[4], header[5], header[6], header[7]]),
            groups: Vec::new(),
        };
        let mut at = 8;
        loop {
            let tag = *b.get(at)?;
            at += 1;
            if tag == END_OF_ATTRIBUTES {
                return Some((r, &b[at..]));
            }
            if tag < 0x10 {
                r.groups.push((tag, Vec::new()));
                continue;
            }
            let len = |at: usize| Some(u16::from_be_bytes([*b.get(at)?, *b.get(at + 1)?]) as usize);
            let name_len = len(at)?;
            let name = b.get(at + 2..at + 2 + name_len)?;
            at += 2 + name_len;
            let value_len = len(at)?;
            let value = b.get(at + 2..at + 2 + value_len)?.to_vec();
            at += 2 + value_len;
            let (_, attrs) = r.groups.last_mut()?;
            match attrs.last_mut() {
                // A further value of the attribute before it, or a member inside a collection
                // (whose structure this does not keep: no operation here reads a collection).
                Some(last) if name.is_empty() => last.values.push(value),
                _ => attrs.push(Attr {
                    tag,
                    name: String::from_utf8_lossy(name).into_owned(),
                    values: vec![value],
                }),
            }
        }
    }

    /// The first attribute named `name` in a group with tag `group`.
    pub fn attr(&self, group: u8, name: &str) -> Option<&Attr> {
        self.groups
            .iter()
            .filter(|(g, _)| *g == group)
            .flat_map(|(_, a)| a)
            .find(|a| a.name == name)
    }

    pub fn op(&self, name: &str) -> Option<&Attr> {
        self.attr(OPERATION_GROUP, name)
    }
}

/// Builds a response: the header, then attributes group by group.
pub struct Writer {
    buf: Vec<u8>,
}

impl Writer {
    /// A response to `request` with `status`, and its operation attributes: the charset and
    /// language every response starts with (RFC 8011 §4.1.4.2).
    pub fn new(request: &Request, status: u16) -> Writer {
        let mut buf = Vec::with_capacity(4096);
        // The version the client spoke, where this printer speaks it.
        let version = if request.version[0] == 1 {
            [1, 1]
        } else {
            [2, 0]
        };
        buf.extend_from_slice(&version);
        buf.extend_from_slice(&status.to_be_bytes());
        buf.extend_from_slice(&request.request_id.to_be_bytes());
        let mut w = Writer { buf };
        w.group(OPERATION_GROUP);
        w.attr(CHARSET, "attributes-charset", b"utf-8");
        w.attr(LANGUAGE, "attributes-natural-language", b"en");
        w
    }

    pub fn group(&mut self, tag: u8) {
        self.buf.push(tag);
    }

    /// One value; an empty `name` adds it to the attribute before.
    pub fn attr(&mut self, tag: u8, name: &str, value: &[u8]) {
        self.buf.push(tag);
        self.buf
            .extend_from_slice(&(name.len() as u16).to_be_bytes());
        self.buf.extend_from_slice(name.as_bytes());
        self.buf
            .extend_from_slice(&(value.len() as u16).to_be_bytes());
        self.buf.extend_from_slice(value);
    }

    /// An attribute with one value or more of the same tag.
    pub fn attrs<V: AsRef<[u8]>>(&mut self, tag: u8, name: &str, values: &[V]) {
        for (i, v) in values.iter().enumerate() {
            self.attr(tag, if i == 0 { name } else { "" }, v.as_ref());
        }
    }

    pub fn strs(&mut self, tag: u8, name: &str, values: &[&str]) {
        self.attrs(tag, name, values);
    }

    pub fn str(&mut self, tag: u8, name: &str, value: &str) {
        self.attr(tag, name, value.as_bytes());
    }

    pub fn int(&mut self, name: &str, v: i32) {
        self.attr(INTEGER, name, &v.to_be_bytes());
    }

    pub fn ints(&mut self, tag: u8, name: &str, values: &[i32]) {
        let v: Vec<[u8; 4]> = values.iter().map(|v| v.to_be_bytes()).collect();
        self.attrs(tag, name, &v);
    }

    pub fn enm(&mut self, name: &str, v: i32) {
        self.attr(ENUM, name, &v.to_be_bytes());
    }

    pub fn bool(&mut self, name: &str, v: bool) {
        self.attr(BOOLEAN, name, &[v as u8]);
    }

    pub fn range(&mut self, name: &str, lo: i32, hi: i32) {
        let mut v = lo.to_be_bytes().to_vec();
        v.extend_from_slice(&hi.to_be_bytes());
        self.attr(RANGE, name, &v);
    }

    /// A resolution in dots per inch (units 3, RFC 8010 §3.9).
    pub fn dpi(&mut self, name: &str, dpi: i32) {
        let mut v = dpi.to_be_bytes().to_vec();
        v.extend_from_slice(&dpi.to_be_bytes());
        v.push(3);
        self.attr(RESOLUTION, name, &v);
    }

    /// A collection value (RFC 8010 §3.1.6): `members` writes its members with
    /// [`Writer::member`]. An empty `name` makes it a further value.
    pub fn collection(&mut self, name: &str, members: impl FnOnce(&mut Writer)) {
        self.attr(BEGIN_COLLECTION, name, &[]);
        members(self);
        self.attr(END_COLLECTION, "", &[]);
    }

    /// One member of a collection: its name, then its value.
    pub fn member(&mut self, tag: u8, name: &str, value: &[u8]) {
        self.attr(MEMBER_NAME, "", name.as_bytes());
        self.attr(tag, "", value);
    }

    pub fn member_int(&mut self, name: &str, v: i32) {
        self.member(INTEGER, name, &v.to_be_bytes());
    }

    /// A collection member whose value is a collection.
    pub fn member_collection(&mut self, name: &str, members: impl FnOnce(&mut Writer)) {
        self.attr(MEMBER_NAME, "", name.as_bytes());
        self.collection("", members);
    }

    pub fn finish(mut self) -> Vec<u8> {
        self.buf.push(END_OF_ATTRIBUTES);
        self.buf
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(op: u16, attrs: &[(u8, &str, &[u8])], data: &[u8]) -> Vec<u8> {
        let mut b = vec![2, 0];
        b.extend_from_slice(&op.to_be_bytes());
        b.extend_from_slice(&7u32.to_be_bytes());
        b.push(OPERATION_GROUP);
        for (tag, name, value) in attrs {
            b.push(*tag);
            b.extend_from_slice(&(name.len() as u16).to_be_bytes());
            b.extend_from_slice(name.as_bytes());
            b.extend_from_slice(&(value.len() as u16).to_be_bytes());
            b.extend_from_slice(value);
        }
        b.push(END_OF_ATTRIBUTES);
        b.extend_from_slice(data);
        b
    }

    #[test]
    fn parses_requests() {
        let b = request(
            0x000B,
            &[
                (CHARSET, "attributes-charset", b"utf-8"),
                (KEYWORD, "requested-attributes", b"printer-state"),
                (KEYWORD, "", b"printer-name"),
            ],
            b"DOC",
        );
        let (r, data) = Request::parse(&b).unwrap();
        assert_eq!((r.operation, r.request_id), (0x000B, 7));
        assert_eq!(
            r.op("requested-attributes").unwrap().texts(),
            ["printer-state", "printer-name"]
        );
        assert_eq!(data, b"DOC");
        assert!(Request::parse(&b[..12]).is_none());
    }

    #[test]
    fn writes_responses() {
        let (r, _) = Request::parse(&request(0x000B, &[], b"")).unwrap();
        let mut w = Writer::new(&r, status::OK);
        w.group(PRINTER_GROUP);
        w.strs(
            KEYWORD,
            "sides-supported",
            &["one-sided", "two-sided-long-edge"],
        );
        w.collection("media-col-default", |w| {
            w.member_int("media-top-margin", 423)
        });
        let out = w.finish();
        // Read back as a request, which has the same layout.
        let (back, rest) = Request::parse(&out).unwrap();
        assert!(rest.is_empty());
        assert_eq!(
            back.attr(PRINTER_GROUP, "sides-supported")
                .unwrap()
                .values
                .len(),
            2
        );
        assert_eq!(
            back.op("attributes-charset").unwrap().text().as_deref(),
            Some("utf-8")
        );
        assert!(back.attr(PRINTER_GROUP, "media-col-default").is_some());
    }
}
