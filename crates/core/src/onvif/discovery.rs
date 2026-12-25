//! WS-Discovery target service, so that clients find the camera by themselves.
use super::xml::{child, child_text, escape, parse, soap_part, unix_now};
use super::{DEVICE_NS, Identity, random_uuid, scopes};
use crate::server::App;
use roxmltree::Node;
use socket2::{Domain, Protocol, SockRef, Socket, Type};
use std::collections::BTreeMap;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::UdpSocket;
use tokio::sync::watch;
use tokio::time::Instant;

const PORT: u16 = 3702;
const GROUP: Ipv4Addr = Ipv4Addr::new(239, 255, 255, 250);
const NS: &str = "http://schemas.xmlsoap.org/ws/2005/04/discovery";
const WSA_NS: &str = "http://schemas.xmlsoap.org/ws/2004/08/addressing";
const NETWORK_NS: &str = "http://www.onvif.org/ver10/network/wsdl";
const ANONYMOUS: &str = "http://schemas.xmlsoap.org/ws/2004/08/addressing/role/anonymous";
/// Tablets join and leave Wi-Fi at any time.
const RESCAN: Duration = Duration::from_secs(15);
const MAX_REQUESTS_PER_SECOND: u32 = 10;

/// Answers WS-Discovery probes on UDP 3702 until shutdown. The caller logs the error;
/// everything but discovery works without the port.
pub async fn discovery(app: Arc<App>, mut shutdown: watch::Receiver<bool>) -> io::Result<()> {
    if !app.config.onvif_enabled() || *shutdown.borrow() {
        return Ok(());
    }
    let socket = bind().map_err(|e| {
        io::Error::new(e.kind(), format!("UDP port {PORT}: {e}; the camera must be added by its address"))
    })?;
    let target = Target::new(&app);
    let mut messages = 0u32;
    let mut interfaces = BTreeMap::new();
    let mut budget = Budget::new(Instant::now());
    let mut rescan = tokio::time::interval(RESCAN);
    let mut buf = vec![0; 8192];
    loop {
        tokio::select! {
            changed = shutdown.changed() => {
                if changed.is_err() || *shutdown.borrow() {
                    break;
                }
            }
            _ = rescan.tick() => {
                let current = suitable_interfaces(&app.config.bind);
                for ip in current.keys().filter(|ip| !interfaces.contains_key(*ip)) {
                    // Fails harmlessly when a second address shares the interface.
                    if let Err(e) = socket.join_multicast_v4(GROUP, *ip) {
                        tracing::debug!("joining the discovery group on {ip}: {e}");
                    }
                    messages = messages.wrapping_add(1);
                    announce(*ip, &target.hello(*ip, messages)).await;
                }
                interfaces = current;
            }
            received = socket.recv_from(&mut buf) => {
                let (len, peer) = match received {
                    Ok(r) => r,
                    Err(e) => {
                        // Errors of earlier replies show up here; never spin on them.
                        tracing::debug!("discovery: {e}");
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        continue;
                    }
                };
                let IpAddr::V4(peer_ip) = peer.ip() else { continue };
                // Answering neighbours only, so it is no use for reflecting traffic.
                let Some(local) = local_address(&interfaces, peer_ip) else { continue };
                let packet = buf.get(..len).unwrap_or_default();
                if let Some(reply) = target.respond(&mut budget, Instant::now(), packet, local, messages.wrapping_add(1)) {
                    messages = messages.wrapping_add(1);
                    if let Err(e) = socket.send_to(reply.as_bytes(), peer).await {
                        tracing::debug!("discovery reply to {peer}: {e}");
                    }
                }
            }
        }
    }
    for ip in interfaces.keys() {
        messages = messages.wrapping_add(1);
        announce(*ip, &target.bye(messages)).await;
    }
    Ok(())
}

fn bind() -> io::Result<UdpSocket> {
    let s = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    // Other discovery programs on the same machine use the port too.
    s.set_reuse_address(true)?;
    #[cfg(any(target_os = "macos", target_os = "ios", target_os = "freebsd"))]
    s.set_reuse_port(true)?;
    s.set_nonblocking(true)?;
    s.bind(&SocketAddr::from((Ipv4Addr::UNSPECIFIED, PORT)).into())?;
    UdpSocket::from_std(s.into())
}

/// Sends a multicast message out of the interface that has the address `ip`.
async fn announce(ip: Ipv4Addr, message: &str) {
    let send = async {
        let s = UdpSocket::bind(SocketAddrV4::new(ip, 0)).await?;
        let r = SockRef::from(&s);
        r.set_multicast_if_v4(&ip)?;
        r.set_multicast_ttl_v4(1)?;
        s.send_to(message.as_bytes(), (GROUP, PORT)).await
    };
    if let Err(e) = send.await {
        tracing::debug!("discovery announcement on {ip}: {e}");
    }
}

type Interfaces = BTreeMap<Ipv4Addr, Ipv4Addr>;

/// Addresses and netmasks. Public addresses are left out: on a router that is the
/// internet side. An explicit `bind` address is taken as it is.
fn suitable_interfaces(bind: &str) -> Interfaces {
    let wanted = bind.parse::<Ipv4Addr>().ok().filter(|ip| !ip.is_unspecified());
    let all = if_addrs::get_if_addrs().unwrap_or_else(|e| {
        tracing::debug!("listing network interfaces: {e}");
        Vec::new()
    });
    all.into_iter()
        .filter_map(|i| match i.addr {
            if_addrs::IfAddr::V4(a) => Some((a.ip, a.netmask)),
            if_addrs::IfAddr::V6(_) => None,
        })
        .filter(|(ip, _)| match wanted {
            Some(w) => *ip == w,
            None => ip.is_private() || ip.is_link_local(),
        })
        .collect()
}

/// Our address in the network of `peer`; the smallest network wins.
fn local_address(interfaces: &Interfaces, peer: Ipv4Addr) -> Option<Ipv4Addr> {
    let peer = u32::from(peer);
    interfaces
        .iter()
        .filter(|(ip, mask)| (u32::from(**ip) ^ peer) & u32::from(**mask) == 0)
        .max_by_key(|(_, mask)| u32::from(**mask))
        .map(|(ip, _)| *ip)
}

/// Limits requests to a steady rate with a burst of two seconds' worth.
struct Budget {
    millis: u32,
    last: Instant,
}

impl Budget {
    const COST: u32 = 1000 / MAX_REQUESTS_PER_SECOND;

    fn new(now: Instant) -> Self {
        Self { millis: 2000, last: now }
    }
    fn take(&mut self, now: Instant) -> bool {
        let passed = now.saturating_duration_since(self.last).as_millis().min(2000) as u32;
        self.last = now;
        self.millis = (self.millis + passed).min(2000);
        let ok = self.millis >= Self::COST;
        if ok {
            self.millis -= Self::COST;
        }
        ok
    }
}

struct Target {
    endpoint: String,
    scopes: Vec<String>,
    port: u16,
    instance: i64,
}

impl Target {
    fn new(app: &App) -> Self {
        let id = Identity::new(&app.config);
        Self {
            endpoint: format!("urn:uuid:{}", id.uuid),
            scopes: scopes(&app.config, &id),
            port: app.config.port,
            instance: unix_now(),
        }
    }

    fn message(&self, action: &str, to: &str, relates_to: Option<&str>, number: u32, body: &str) -> String {
        let relates =
            relates_to.map_or(String::new(), |r| format!("<a:RelatesTo>{}</a:RelatesTo>", escape(r)));
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
             <s:Envelope xmlns:s=\"{}\" xmlns:a=\"{WSA_NS}\" xmlns:d=\"{NS}\" xmlns:dn=\"{NETWORK_NS}\" \
             xmlns:tds=\"{DEVICE_NS}\"><s:Header><a:Action>{NS}/{action}</a:Action>\
             <a:MessageID>urn:uuid:{}</a:MessageID>{relates}<a:To>{to}</a:To>\
             <d:AppSequence InstanceId=\"{}\" MessageNumber=\"{number}\"/></s:Header>\
             <s:Body>{body}</s:Body></s:Envelope>",
            super::xml::SOAP12,
            random_uuid(),
            self.instance
        )
    }

    fn reference(&self) -> String {
        format!("<a:EndpointReference><a:Address>{}</a:Address></a:EndpointReference>", self.endpoint)
    }

    fn description(&self, ip: Ipv4Addr) -> String {
        format!(
            "{}<d:Types>dn:NetworkVideoTransmitter tds:Device</d:Types><d:Scopes>{}</d:Scopes>\
             <d:XAddrs>http://{ip}:{}/onvif/device_service</d:XAddrs><d:MetadataVersion>1</d:MetadataVersion>",
            self.reference(),
            escape(&self.scopes.join(" ")),
            self.port
        )
    }

    fn hello(&self, ip: Ipv4Addr, number: u32) -> String {
        let body = format!("<d:Hello>{}</d:Hello>", self.description(ip));
        self.message("Hello", "urn:schemas-xmlsoap-org:ws:2005:04:discovery", None, number, &body)
    }

    fn bye(&self, number: u32) -> String {
        let body = format!("<d:Bye>{}</d:Bye>", self.reference());
        self.message("Bye", "urn:schemas-xmlsoap-org:ws:2005:04:discovery", None, number, &body)
    }

    /// Limits the rate before parsing, so that a flood costs next to nothing.
    fn respond(
        &self,
        budget: &mut Budget,
        now: Instant,
        packet: &[u8],
        local: Ipv4Addr,
        number: u32,
    ) -> Option<String> {
        // Hellos and the like are not for us and must not use up the budget.
        let relevant = |word: &[u8]| packet.windows(word.len()).any(|w| w == word);
        if !(relevant(b"Probe") || relevant(b"Resolve")) || !budget.take(now) {
            return None;
        }
        self.answer(packet, local, number)
    }

    /// `None` for anything but a Probe or Resolve that is meant for this camera.
    fn answer(&self, packet: &[u8], local: Ipv4Addr, number: u32) -> Option<String> {
        let doc = parse(packet)?;
        let id = child_text(soap_part(&doc, "Header")?, "MessageID").filter(|id| id.len() <= 128)?;
        let body = soap_part(&doc, "Body")?;
        let request = body.children().find(|n| n.is_element() && n.tag_name().namespace() == Some(NS))?;
        let kind = match request.tag_name().name() {
            "Probe" if self.matches(request) => "Probe",
            "Resolve" => {
                let wanted = child(request, "EndpointReference").and_then(|e| child_text(e, "Address"))?;
                if !wanted.eq_ignore_ascii_case(&self.endpoint) {
                    return None;
                }
                "Resolve"
            }
            _ => return None,
        };
        let body = format!(
            "<d:{kind}Matches><d:{kind}Match>{}</d:{kind}Match></d:{kind}Matches>",
            self.description(local)
        );
        Some(self.message(&format!("{kind}Matches"), ANONYMOUS, Some(id), number, &body))
    }

    fn matches(&self, probe: Node<'_, '_>) -> bool {
        let types_ok = child(probe, "Types").is_none_or(|node| {
            node.text().unwrap_or("").split_whitespace().all(|t| {
                let (prefix, name) = t.split_once(':').map_or((None, t), |(p, n)| (Some(p), n));
                // Some clients forget to declare the prefix.
                let ns = node.lookup_namespace_uri(prefix);
                match name {
                    "NetworkVideoTransmitter" => ns.is_none_or(|ns| ns == NETWORK_NS),
                    "Device" => ns.is_none_or(|ns| ns == DEVICE_NS),
                    _ => false,
                }
            })
        });
        types_ok
            && child(probe, "Scopes").is_none_or(|node| {
                let exact = match node.attribute("MatchBy").unwrap_or("") {
                    "" => false,
                    rule if rule.ends_with("/rfc2396") || rule.ends_with("/rfc3986") => false,
                    rule if rule.ends_with("/strcmp0") => true,
                    _ => return false,
                };
                node.text().unwrap_or("").split_whitespace().all(|wanted| {
                    self.scopes
                        .iter()
                        .any(|have| if exact { have == wanted } else { scope_matches(wanted, have) })
                })
            })
    }
}

/// `wanted` equals `have` or is a prefix of it that ends at a path segment.
fn scope_matches(wanted: &str, have: &str) -> bool {
    let wanted = wanted.trim_end_matches('/').to_ascii_lowercase();
    let have = have.to_ascii_lowercase();
    have.strip_prefix(&wanted).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Config;

    fn target() -> Target {
        let config = Config { name: "Büro <1>".into(), device_id: "x".into(), ..Config::default() };
        let id = Identity::new(&config);
        Target {
            endpoint: format!("urn:uuid:{}", id.uuid),
            scopes: scopes(&config, &id),
            port: 8080,
            instance: 1,
        }
    }

    fn request(body: &str) -> String {
        format!(
            "<e:Envelope xmlns:e=\"http://www.w3.org/2003/05/soap-envelope\" xmlns:w=\"{WSA_NS}\" xmlns:d=\"{NS}\" \
             xmlns:n=\"{NETWORK_NS}\"><e:Header><w:MessageID>uuid:&lt;1></w:MessageID></e:Header>\
             <e:Body>{body}</e:Body></e:Envelope>"
        )
    }

    #[test]
    fn probes() {
        let t = target();
        let ip = Ipv4Addr::new(192, 168, 1, 5);
        let ask = |b: &str| t.answer(request(b).as_bytes(), ip, 1);
        for yes in [
            "<d:Probe/>",
            "<d:Probe><d:Types/></d:Probe>",
            "<d:Probe><d:Types>n:NetworkVideoTransmitter</d:Types>\
             <d:Scopes>onvif://www.onvif.org/Profile/Streaming onvif://www.onvif.org/type</d:Scopes></d:Probe>",
            "<d:Probe><d:Types>undeclared:NetworkVideoTransmitter</d:Types></d:Probe>",
        ] {
            let reply = ask(yes).expect(yes);
            assert!(reply.contains("http://192.168.1.5:8080/onvif/device_service"));
            assert!(reply.len() < 2048, "{}", reply.len());
            let doc = parse(reply.as_bytes()).unwrap();
            let header = soap_part(&doc, "Header").unwrap();
            assert_eq!(child_text(header, "RelatesTo"), Some("uuid:<1>"));
        }
        for no in [
            "<d:Probe><d:Types>n:Printer</d:Types></d:Probe>",
            "<d:Probe><d:Types>w:NetworkVideoTransmitter</d:Types></d:Probe>",
            "<d:Probe><d:Scopes>onvif://www.onvif.org/Prof</d:Scopes></d:Probe>",
            "<d:Probe><d:Scopes MatchBy=\"http://x/strcmp0\">onvif://www.onvif.org/type</d:Scopes></d:Probe>",
            "<d:Resolve><w:EndpointReference><w:Address>urn:uuid:other</w:Address></w:EndpointReference></d:Resolve>",
            "<d:Hello/>",
            "",
        ] {
            assert!(ask(no).is_none(), "{no}");
        }
        let resolve = format!(
            "<d:Resolve><w:EndpointReference><w:Address>{}</w:Address></w:EndpointReference></d:Resolve>",
            t.endpoint
        );
        assert!(ask(&resolve).unwrap().contains("ResolveMatch>"));
        assert!(t.answer(b"\xff garbage", ip, 1).is_none());
    }

    #[test]
    fn floods_are_limited_before_parsing() {
        let (t, ip, now) = (target(), Ipv4Addr::new(192, 168, 1, 5), Instant::now());
        let probe = request("<d:Probe/>");
        let mut budget = Budget::new(now);
        // Announcements of other devices are common and cost nothing.
        for _ in 0..100 {
            assert!(t.respond(&mut budget, now, request("<d:Hello/>").as_bytes(), ip, 1).is_none());
        }
        assert!(t.respond(&mut budget, now, probe.as_bytes(), ip, 1).is_some());
        for _ in 0..100 {
            assert!(t.respond(&mut budget, now, b"<Probe", ip, 1).is_none());
        }
        assert!(t.respond(&mut budget, now, probe.as_bytes(), ip, 1).is_none(), "parsed without limit");
        let later = now + Duration::from_secs(1);
        assert!(t.respond(&mut budget, later, probe.as_bytes(), ip, 1).is_some());
    }

    #[test]
    fn neighbours_only() {
        let v4 = |s: &str| s.parse::<Ipv4Addr>().unwrap();
        let i: Interfaces =
            [("192.168.1.5", "255.255.255.0"), ("10.0.0.1", "255.0.0.0"), ("10.1.0.1", "255.255.0.0")]
                .map(|(a, m)| (v4(a), v4(m)))
                .into();
        assert_eq!(local_address(&i, v4("192.168.1.77")), Some(v4("192.168.1.5")));
        assert_eq!(local_address(&i, v4("10.1.2.3")), Some(v4("10.1.0.1")));
        assert_eq!(local_address(&i, v4("10.2.2.3")), Some(v4("10.0.0.1")));
        assert_eq!(local_address(&i, v4("8.8.8.8")), None);
    }

    #[test]
    fn requests_are_limited() {
        let t = Instant::now();
        let mut b = Budget::new(t);
        assert_eq!((0..100).filter(|_| b.take(t)).count(), 20);
        let later = t + Duration::from_secs(1);
        assert_eq!((0..100).filter(|_| b.take(later)).count(), 10);
    }
}
