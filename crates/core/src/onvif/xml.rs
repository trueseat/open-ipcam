//! XML input and output helpers, and xsd date and duration formats.
use roxmltree::{Document, Node, ParsingOptions};
use std::borrow::Cow;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const SOAP12: &str = "http://www.w3.org/2003/05/soap-envelope";
const SOAP11: &str = "http://schemas.xmlsoap.org/soap/envelope/";
/// Real requests are below 4 KiB.
const MAX_BYTES: usize = 8 * 1024;
const MAX_NODES: u32 = 500;
/// The parser compares each attribute and namespace of an element with the others.
/// Every one of them needs an equals sign, and real requests have about 30.
const MAX_EQUALS: usize = 128;

/// Refuses DTDs (and with them custom entities) and input that is large or slow to
/// parse, as this runs before any login.
/// The parser keeps nodes in a flat list, so nesting costs no stack.
pub fn parse(body: &[u8]) -> Option<Document<'_>> {
    if body.len() > MAX_BYTES || body.iter().filter(|b| **b == b'=').count() > MAX_EQUALS {
        return None;
    }
    let text = std::str::from_utf8(body).ok()?.trim_start_matches('\u{feff}').trim_start();
    let opt = ParsingOptions { allow_dtd: false, nodes_limit: MAX_NODES, ..Default::default() };
    Document::parse_with_options(text, opt).ok()
}

/// `name` is `Header` or `Body`.
pub fn soap_part<'a, 'i>(doc: &'a Document<'i>, name: &str) -> Option<Node<'a, 'i>> {
    let root = doc.root_element();
    let ns = root.tag_name().namespace()?;
    if root.tag_name().name() != "Envelope" || (ns != SOAP12 && ns != SOAP11) {
        return None;
    }
    root.children().find(|n| n.has_tag_name((ns, name)))
}

/// Child element by local name, whatever its namespace.
pub fn child<'a, 'i>(node: Node<'a, 'i>, name: &str) -> Option<Node<'a, 'i>> {
    node.children().find(|n| n.is_element() && n.tag_name().name() == name)
}

pub fn child_text<'a>(node: Node<'a, '_>, name: &str) -> Option<&'a str> {
    child(node, name)?.text().map(str::trim)
}

/// Escapes for text and attribute values, dropping characters XML forbids.
pub fn escape(s: &str) -> Cow<'_, str> {
    let plain = |c: char| {
        !matches!(c, '&' | '<' | '>' | '"' | '\'' | '\u{fffe}' | '\u{ffff}') && (c >= ' ' || c == '\t')
    };
    if s.chars().all(plain) {
        return Cow::Borrowed(s);
    }
    let mut out = String::with_capacity(s.len() + 16);
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            '\n' | '\r' => out.push(' '),
            c if plain(c) => out.push(c),
            _ => {}
        }
    }
    Cow::Owned(out)
}

pub fn unix_now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

pub struct Civil {
    pub year: i64,
    pub month: i64,
    pub day: i64,
    pub hour: i64,
    pub minute: i64,
    pub second: i64,
}

/// Proleptic Gregorian UTC date; years are counted from 1 March so that the leap
/// day comes last.
pub fn civil(unix: i64) -> Civil {
    let (days, secs) = (unix.div_euclid(86_400), unix.rem_euclid(86_400));
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    Civil {
        year: yoe + era * 400 + i64::from(month <= 2),
        month,
        day: doy - (153 * mp + 2) / 5 + 1,
        hour: secs / 3600,
        minute: secs / 60 % 60,
        second: secs % 60,
    }
}

fn unix_days(year: i64, month: i64, day: i64) -> i64 {
    let y = year - i64::from(month <= 2);
    let yoe = y.rem_euclid(400);
    let doy = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + day - 1;
    y.div_euclid(400) * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}

pub fn format_time(unix: i64) -> String {
    let c = civil(unix);
    format!("{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z", c.year, c.month, c.day, c.hour, c.minute, c.second)
}

/// `xsd:dateTime` to Unix seconds; without a zone it is taken as UTC.
pub fn parse_time(s: &str) -> Option<i64> {
    let (date, time) = s.trim().split_once('T')?;
    let nums = |s: &str, sep: char| -> Option<[i64; 3]> {
        let mut it = s.split(sep).map(|p| {
            let digits = (1..=4).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_digit());
            digits.then(|| p.parse::<i64>().ok()).flatten()
        });
        let out = [it.next()??, it.next()??, it.next()??];
        it.next().is_none().then_some(out)
    };
    let [y, mo, d] = nums(date, '-')?;
    let zone_at = time.find(['Z', '+', '-']).unwrap_or(time.len());
    let (clock, zone) = (time.get(..zone_at)?, time.get(zone_at..)?);
    let [h, mi, sec] = nums(clock.split('.').next()?, ':')?;
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 24 || mi > 59 || sec > 60 {
        return None;
    }
    let offset = match zone {
        "" | "Z" => 0,
        z => {
            let (zh, zm) = z.get(1..)?.split_once(':')?;
            let secs = i64::from(zh.parse::<u8>().ok()?) * 3600 + i64::from(zm.parse::<u8>().ok()?) * 60;
            if z.starts_with('-') { -secs } else { secs }
        }
    };
    Some(unix_days(y, mo, d) * 86_400 + h * 3600 + mi * 60 + sec - offset)
}

/// `xsd:duration` such as `PT60S`; years and months are approximated.
pub fn parse_duration(s: &str) -> Option<Duration> {
    let mut rest = s.trim().strip_prefix('P')?;
    let mut in_time = false;
    let mut total = 0f64;
    let mut any = false;
    while !rest.is_empty() {
        if let Some(r) = rest.strip_prefix('T') {
            in_time = true;
            rest = r;
            continue;
        }
        let end = rest.find(|c: char| !c.is_ascii_digit() && c != '.')?;
        let value: f64 = rest.get(..end)?.parse().ok()?;
        let mut tail = rest.get(end..)?.chars();
        total += value
            * match (tail.next()?, in_time) {
                ('Y', false) => 31_536_000.0,
                ('M', false) => 2_592_000.0,
                ('D', false) => 86_400.0,
                ('H', true) => 3600.0,
                ('M', true) => 60.0,
                ('S', true) => 1.0,
                _ => return None,
            };
        any = true;
        rest = tail.as_str();
    }
    // A century is more than any caller accepts and far from overflowing.
    any.then(|| Duration::from_secs_f64(total.clamp(0.0, 3.2e9)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times() {
        assert_eq!(format_time(0), "1970-01-01T00:00:00Z");
        assert_eq!(format_time(951_782_400), "2000-02-29T00:00:00Z");
        for t in [0, 951_782_400, 1_798_761_599, 4_102_444_800, 68_169_600] {
            assert_eq!(parse_time(&format_time(t)), Some(t));
        }
        assert_eq!(parse_time("1970-01-01T02:00:00.250+02:00"), Some(0));
        assert_eq!(parse_time("1970-01-01T00:00:00"), Some(0));
        for bad in [
            "",
            "T",
            "1970-01-01",
            "1970-13-01T00:00:00Z",
            "a-b-cT0:0:0Z",
            "1970-01-01T00:00:00é",
            "1-1-1T1:1:1+é",
        ] {
            assert_eq!(parse_time(bad), None, "{bad}");
        }
    }

    #[test]
    fn durations() {
        assert_eq!(parse_duration("PT60S"), Some(Duration::from_secs(60)));
        assert_eq!(parse_duration("P0Y0M1DT1H1M0.5S"), Some(Duration::from_millis(90_060_500)));
        assert!(parse_duration("PT99999999999999999999999999S").is_some());
        for bad in ["", "P", "PT", "60", "PT5", "PT..S", "-PT5S", "PTé"] {
            assert_eq!(parse_duration(bad), None, "{bad}");
        }
    }

    #[test]
    fn hostile_xml_is_refused() {
        assert!(parse(b"<!DOCTYPE a [<!ENTITY x 'y'>]><a>&x;</a>").is_none());
        assert!(parse(&[b'<'; 40_000]).is_none());
        assert!(parse("<a>".repeat(5000).as_bytes()).is_none());
        assert!(parse(b"\xff\xfe").is_none());
        assert!(parse(b"\xef\xbb\xbf<a/>").is_some());
    }

    #[test]
    fn attribute_floods_are_refused_unparsed() {
        // Both fit into the size limit, but take quadratic time to parse.
        let attributes: String = (0..900).map(|i| format!("a{i}='' ")).collect();
        let namespaces: String = (0..600).map(|i| format!("xmlns:a{i}='b' ")).collect();
        for flood in [attributes, namespaces] {
            let text = format!("<a {flood}/>");
            assert!(text.len() < 12_000 && parse(text.as_bytes()).is_none());
        }
        let normal: String = (0..60).map(|i| format!("xmlns:a{i}='b' ")).collect();
        assert!(parse(format!("<a {normal}/>").as_bytes()).is_some());
    }

    #[test]
    fn escaping() {
        assert_eq!(escape("a<b>&\"'\u{0}\u{1b}"), "a&lt;b&gt;&amp;&quot;&apos;");
        assert!(matches!(escape("plain ü"), Cow::Borrowed(_)));
    }
}
