//! RTSP request parsing. Input is untrusted; everything has a hard limit.
use bytes::{Buf, BytesMut};

const MAX_HEAD: usize = 8 * 1024;
const MAX_HEADERS: usize = 64;
const MAX_BODY: usize = 4 * 1024;

#[derive(Debug, PartialEq, Eq)]
pub struct Request {
    pub method: String,
    pub uri: String,
    headers: Vec<(String, String)>,
    pub body_len: usize,
}

impl Request {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Item {
    Request(Request),
    /// An interleaved packet (receiver report) was skipped.
    Interleaved,
}

/// The connection cannot be parsed any further; answer with this status and close.
#[derive(Debug, PartialEq, Eq)]
pub struct Fatal(pub u16);

/// Incremental parser. Bodies and interleaved data are discarded as they
/// arrive, so the buffer never needs to hold more than one request head.
#[derive(Default)]
pub struct Parser {
    pub buf: BytesMut,
    skip: usize,
}

impl Parser {
    /// `Ok(None)` means more input is needed.
    pub fn next(&mut self) -> Result<Option<Item>, Fatal> {
        let n = self.skip.min(self.buf.len());
        self.buf.advance(n);
        self.skip -= n;
        if self.skip > 0 {
            return Ok(None);
        }
        // Stray line ends between messages are harmless.
        while matches!(self.buf.first(), Some(b'\r' | b'\n')) {
            self.buf.advance(1);
        }
        if self.buf.first() == Some(&b'$') {
            if self.buf.len() < 4 {
                return Ok(None);
            }
            let len = u16::from_be_bytes([self.buf[2], self.buf[3]]) as usize;
            self.buf.advance(4);
            let n = len.min(self.buf.len());
            self.buf.advance(n);
            self.skip = len - n;
            return Ok(Some(Item::Interleaved));
        }
        let window = &self.buf[..self.buf.len().min(MAX_HEAD)];
        let Some(end) = window.windows(4).position(|w| w == b"\r\n\r\n") else {
            return if self.buf.len() >= MAX_HEAD { Err(Fatal(400)) } else { Ok(None) };
        };
        let head = self.buf.split_to(end + 4);
        let req = parse_head(&head[..end])?;
        self.skip = req.body_len;
        Ok(Some(Item::Request(req)))
    }
}

fn parse_head(head: &[u8]) -> Result<Request, Fatal> {
    let head = std::str::from_utf8(head).map_err(|_| Fatal(400))?;
    let mut lines = head.split("\r\n");
    let mut first = lines.next().unwrap_or_default().split(' ').filter(|s| !s.is_empty());
    let (Some(method), Some(uri), Some(version), None) =
        (first.next(), first.next(), first.next(), first.next())
    else {
        return Err(Fatal(400));
    };
    if !version.starts_with("RTSP/") {
        return Err(Fatal(400));
    }
    if version != "RTSP/1.0" {
        return Err(Fatal(505));
    }
    // The URI is echoed in response headers.
    if !method.bytes().all(|b| b.is_ascii_uppercase() || b == b'_')
        || !uri.bytes().all(|b| b.is_ascii_graphic())
    {
        return Err(Fatal(400));
    }
    let mut headers = Vec::new();
    for line in lines {
        let (k, v) = line.split_once(':').ok_or(Fatal(400))?;
        if headers.len() >= MAX_HEADERS || v.bytes().any(|b| b < 0x20 && b != b'\t' || b == 0x7f) {
            return Err(Fatal(400));
        }
        headers.push((k.trim().to_string(), v.trim().to_string()));
    }
    let mut req = Request { method: method.into(), uri: uri.into(), headers, body_len: 0 };
    if let Some(v) = req.header("content-length") {
        req.body_len = v.parse().map_err(|_| Fatal(400))?;
        if req.body_len > MAX_BODY {
            return Err(Fatal(413));
        }
    }
    Ok(req)
}

/// What a request URI refers to.
#[derive(Debug, PartialEq, Eq, Default)]
pub struct Target {
    /// `rtsp://host:port` without credentials; empty when the client sent none.
    pub origin: String,
    /// First path segment, lower case, without `.sdp`.
    pub stream: String,
    pub track: Option<usize>,
}

impl Target {
    pub fn parse(uri: &str) -> Self {
        let (origin, path) = match uri.split_once("://") {
            Some((scheme, rest)) => {
                let (auth, path) = rest.split_at(rest.find(['/', '?']).unwrap_or(rest.len()));
                let host = auth.rsplit_once('@').map_or(auth, |(_, h)| h);
                (format!("{scheme}://{host}"), path)
            }
            None => (String::new(), uri),
        };
        let lower = path.to_ascii_lowercase();
        let track = lower.rfind("trackid=").and_then(|i| {
            let digits = &lower[i + 8..];
            let end = digits.find(|c: char| !c.is_ascii_digit()).unwrap_or(digits.len());
            digits[..end].parse().ok()
        });
        let seg =
            lower.split('?').next().unwrap_or_default().split('/').find(|s| !s.is_empty()).unwrap_or("");
        let seg = if seg.starts_with("trackid=") || seg == "*" { "" } else { seg };
        Self { origin, stream: seg.strip_suffix(".sdp").unwrap_or(seg).to_string(), track }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transport {
    /// Channels, if the client chose some.
    Tcp(Option<(u8, u8)>),
    /// Client RTP and RTCP ports.
    Udp(u16, u16),
}

/// First transport on offer that we support. A `destination` is ignored on
/// purpose: media only ever goes to the peer itself.
pub fn parse_transport(header: &str) -> Option<Transport> {
    header.split(',').find_map(|offer| {
        let mut parts = offer.split(';').map(str::trim);
        let proto = parts.next()?.to_ascii_uppercase();
        let (mut channels, mut ports, mut multicast) = (None, None, false);
        for p in parts {
            let (k, v) = p.split_once('=').unwrap_or((p, ""));
            match k.trim().to_ascii_lowercase().as_str() {
                "multicast" => multicast = true,
                "mode" if !v.trim_matches('"').eq_ignore_ascii_case("play") => return None,
                "interleaved" => channels = pair::<u8>(v),
                "client_port" => ports = pair::<u16>(v),
                _ => {}
            }
        }
        match proto.as_str() {
            _ if multicast => None,
            "RTP/AVP/TCP" => Some(Transport::Tcp(channels)),
            "RTP/AVP" | "RTP/AVP/UDP" => ports.filter(|(a, _)| *a >= 1024).map(|(a, b)| Transport::Udp(a, b)),
            _ => None,
        }
    })
}

fn pair<T: std::str::FromStr + Copy + PartialEq + TryFrom<u32>>(s: &str) -> Option<(T, T)>
where
    u32: From<T>,
{
    let (a, b) = match s.split_once('-') {
        Some((a, b)) => (a.trim().parse::<T>().ok()?, b.trim().parse::<T>().ok()?),
        None => {
            let a = s.trim().parse::<T>().ok()?;
            (a, T::try_from(u32::from(a) + 1).ok()?)
        }
    };
    (a != b).then_some((a, b))
}

pub fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        405 => "Method Not Allowed",
        413 => "Request Entity Too Large",
        451 => "Parameter Not Understood",
        454 => "Session Not Found",
        455 => "Method Not Valid in This State",
        461 => "Unsupported Transport",
        501 => "Not Implemented",
        503 => "Service Unavailable",
        505 => "RTSP Version Not Supported",
        551 => "Option Not Supported",
        _ => "Error",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parser(b: &[u8]) -> Parser {
        Parser { buf: BytesMut::from(b), skip: 0 }
    }

    #[test]
    fn requests_and_interleaved_data() {
        let mut p = parser(b"\r\nOPTIONS * RTSP/1.0\r\nCSeq: 1\r\nContent-Length: 3\r\n\r\nab");
        let Ok(Some(Item::Request(r))) = p.next() else { panic!() };
        assert_eq!((r.method.as_str(), r.uri.as_str(), r.header("cseq")), ("OPTIONS", "*", Some("1")));
        assert_eq!(p.next(), Ok(None));
        p.buf.extend_from_slice(b"c$\x01\x00\x05he");
        assert_eq!(p.next(), Ok(Some(Item::Interleaved)));
        assert_eq!(p.next(), Ok(None));
        p.buf.extend_from_slice(b"lloPLAY / RTSP/1.0\r\n\r\n$");
        assert!(matches!(p.next(), Ok(Some(Item::Request(r))) if r.method == "PLAY"));
        assert_eq!(p.next(), Ok(None));
    }

    #[test]
    fn hostile_input_is_rejected() {
        for (bad, status) in [
            (&b"GARBAGE\r\n\r\n"[..], 400),
            (b"PLAY / RTSP/2.0\r\n\r\n", 505),
            (b"PLAY / RTSP/1.0\r\nnocolon\r\n\r\n", 400),
            (b"PLAY / RTSP/1.0\r\nContent-Length: -1\r\n\r\n", 400),
            (b"PLAY / RTSP/1.0\r\nContent-Length: 99999999\r\n\r\n", 413),
            (b"PLAY /a\nX:b RTSP/1.0\r\n\r\n", 400),
            (b"\xff\xfe\r\n\r\n", 400),
        ] {
            assert_eq!(parser(bad).next(), Err(Fatal(status)), "{bad:?}");
        }
        assert_eq!(parser(&vec![b'A'; MAX_HEAD]).next(), Err(Fatal(400)));
        let many = format!("PLAY / RTSP/1.0\r\n{}\r\n", "a:b\r\n".repeat(MAX_HEADERS + 1));
        assert_eq!(parser(many.as_bytes()).next(), Err(Fatal(400)));
    }

    #[test]
    fn targets() {
        let t = |u| {
            let t = Target::parse(u);
            (t.origin, t.stream, t.track)
        };
        let o = "rtsp://h:8080".to_string();
        assert_eq!(t("rtsp://h:8080/h264_aac.sdp"), (o.clone(), "h264_aac".into(), None));
        assert_eq!(t("rtsp://u:p@h:8080/H264_aac.sdp/?a=b/c"), (o.clone(), "h264_aac".into(), None));
        assert_eq!(t("rtsp://h:8080/h264_aac.sdp/trackID=1"), (o.clone(), "h264_aac".into(), Some(1)));
        assert_eq!(t("rtsp://h:8080/h264_aac.sdp?x=1/trackID=12/"), (o.clone(), "h264_aac".into(), Some(12)));
        assert_eq!(t("rtsp://h:8080"), (o, String::new(), None));
        assert_eq!(t("*"), (String::new(), String::new(), None));
        assert_eq!(Target::parse("/x/trackID=99999999999999999999999").track, None);
    }

    #[test]
    fn transports() {
        use Transport::*;
        assert_eq!(parse_transport("RTP/AVP/TCP;unicast;interleaved=2-3"), Some(Tcp(Some((2, 3)))));
        assert_eq!(parse_transport("RTP/AVP/TCP;interleaved=900-901"), Some(Tcp(None)));
        assert_eq!(parse_transport("RTP/AVP;unicast;client_port=5000-5001"), Some(Udp(5000, 5001)));
        assert_eq!(parse_transport("RTP/AVP/UDP;unicast;client_port=5000"), Some(Udp(5000, 5001)));
        assert_eq!(parse_transport("RTP/AVP;unicast;client_port=65535"), None);
        assert_eq!(parse_transport("RTP/AVP;unicast;client_port=80-81"), None);
        assert_eq!(parse_transport("RTP/AVP;multicast;client_port=5000-5001"), None);
        assert_eq!(parse_transport("RTP/SAVP;unicast;client_port=1-2, RTP/AVP/TCP;unicast"), Some(Tcp(None)));
    }
}
