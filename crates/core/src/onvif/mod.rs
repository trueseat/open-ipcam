//! ONVIF device, media and event services plus WS-Discovery.
//!
//! Covers what Home Assistant's ONVIF integration calls, and answers everything
//! else with a proper fault. PTZ and imaging are not advertised.
mod auth;
mod discovery;
mod events;
mod xml;

pub use discovery::discovery;

use crate::server::{App, Login};
use crate::{Config, Hub};
use events::{Motion, Pulled};
use roxmltree::{Document, Node};
use sha1::{Digest, Sha1};
use std::fmt::Write;
use std::net::IpAddr;
use std::time::Duration;
use xml::{child, child_text, escape, format_time, unix_now};

const DEVICE_NS: &str = "http://www.onvif.org/ver10/device/wsdl";
const MEDIA_NS: &str = "http://www.onvif.org/ver10/media/wsdl";
const EVENTS_NS: &str = "http://www.onvif.org/ver10/events/wsdl";
const WSNT_NS: &str = "http://docs.oasis-open.org/wsn/b-2";

const MANUFACTURER: &str = "open-ipcam";
const MODEL: &str = "Network Camera";
const VERSION: &str = env!("CARGO_PKG_VERSION");
const PROFILE: &str = "main";
const SOURCE: &str = "video";
const SOURCE_CONFIG: &str = "video_config";
const ENCODER: &str = "h264";
const SUBSCRIPTION_PATH: &str = "/onvif/subscription/";
const MOTION_TOPIC: &str = "RuleEngine/CellMotionDetector/Motion";
const MAX_PULL: usize = 100;

pub struct SoapReply {
    pub status: u16,
    /// Body is always `application/soap+xml; charset=utf-8`.
    pub body: String,
}

/// State shared by requests (event subscriptions, seen nonces).
#[derive(Default)]
pub struct Onvif {
    auth: auth::Auth,
    events: events::Events,
}

/// Stable identifiers derived from `Config::device_id`.
struct Identity {
    /// Locally administered, so it never clashes with a real network card.
    mac: String,
    uuid: String,
}

impl Identity {
    fn new(config: &Config) -> Self {
        let id = if config.device_id.is_empty() { &config.name } else { &config.device_id };
        let h: [u8; 20] = Sha1::digest(id.as_bytes()).into();
        let mac = format!(
            "{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
            (h[0] & 0xfc) | 0x02,
            h[1],
            h[2],
            h[3],
            h[4],
            h[5]
        );
        let is_uuid = id.len() == 36
            && id.bytes().enumerate().all(|(i, b)| match i {
                8 | 13 | 18 | 23 => b == b'-',
                _ => b.is_ascii_hexdigit(),
            });
        let mut u = [0; 16];
        u.copy_from_slice(&h[4..]);
        Self { mac, uuid: if is_uuid { id.to_ascii_lowercase() } else { format_uuid(u, 5) } }
    }
    fn serial(&self) -> String {
        self.mac.replace(':', "")
    }
}

fn format_uuid(mut b: [u8; 16], version: u8) -> String {
    b[6] = (b[6] & 0x0f) | (version << 4);
    b[8] = (b[8] & 0x3f) | 0x80;
    let mut s = String::with_capacity(36);
    for (i, x) in b.iter().enumerate() {
        if matches!(i, 4 | 6 | 8 | 10) {
            s.push('-');
        }
        let _ = write!(s, "{x:02x}");
    }
    s
}

fn random_uuid() -> String {
    let mut b = [0; 16];
    if getrandom::fill(&mut b).is_err() {
        // Uniqueness is enough here, nothing relies on it being secret.
        b = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos())
            .to_be_bytes();
    }
    format_uuid(b, 4)
}

fn percent_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(b as char);
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

/// Home Assistant reads name, hardware and MAC (its unique id) from these.
fn scopes(config: &Config, id: &Identity) -> Vec<String> {
    let base = "onvif://www.onvif.org";
    vec![
        format!("{base}/type/video_encoder"),
        format!("{base}/type/Network_Video_Transmitter"),
        format!("{base}/Profile/Streaming"),
        format!("{base}/name/{}", percent_encode(&config.name)),
        format!("{base}/hardware/{}", percent_encode(MODEL)),
        format!("{base}/MAC/{}", id.mac),
    ]
}

struct Fault {
    /// The camera cannot, rather than the request being wrong.
    receiver: bool,
    code: &'static str,
    detail: Option<&'static str>,
    reason: &'static str,
}

/// Home Assistant takes any text containing "auth" for a wrong password, and
/// "not implemented" for an operation it can do without.
const NOT_AUTHORIZED: Fault = Fault {
    receiver: false,
    code: "NotAuthorized",
    detail: None,
    reason: "Not authorized: wrong or missing user name or password",
};
/// Must not contain "auth": Home Assistant would ask the user for a new password.
const BUSY: Fault = Fault {
    receiver: true,
    code: "Action",
    detail: None,
    reason: "Too many wrong passwords from this address, try again in a few seconds",
};
const NOT_IMPLEMENTED: Fault = Fault {
    receiver: true,
    code: "ActionNotSupported",
    detail: None,
    reason: "This optional operation is not implemented",
};
const MALFORMED: Fault =
    Fault { receiver: false, code: "WellFormed", detail: None, reason: "Malformed SOAP request" };

fn invalid(detail: &'static str, reason: &'static str) -> Fault {
    Fault { receiver: false, code: "InvalidArgVal", detail: Some(detail), reason }
}

fn no_subscription() -> Fault {
    invalid("InvalidSubscription", "The subscription does not exist or has expired")
}

impl Fault {
    fn reply(&self) -> SoapReply {
        let side = if self.receiver { "Receiver" } else { "Sender" };
        let detail = self
            .detail
            .map_or(String::new(), |d| format!("<s:Subcode><s:Value>ter:{d}</s:Value></s:Subcode>"));
        let body = format!(
            "<s:Fault><s:Code><s:Value>s:{side}</s:Value><s:Subcode><s:Value>ter:{}</s:Value>{detail}</s:Subcode></s:Code>\
             <s:Reason><s:Text xml:lang=\"en\">{}</s:Text></s:Reason></s:Fault>",
            self.code,
            escape(self.reason)
        );
        SoapReply { status: if self.receiver { 500 } else { 400 }, body: envelope("", &body) }
    }
}

fn envelope(header: &str, body: &str) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <s:Envelope xmlns:s=\"{}\" xmlns:a=\"http://www.w3.org/2005/08/addressing\" \
         xmlns:tt=\"http://www.onvif.org/ver10/schema\" xmlns:tds=\"{DEVICE_NS}\" xmlns:trt=\"{MEDIA_NS}\" \
         xmlns:tev=\"{EVENTS_NS}\" xmlns:wsnt=\"{WSNT_NS}\" xmlns:wstop=\"http://docs.oasis-open.org/wsn/t-1\" \
         xmlns:tns1=\"http://www.onvif.org/ver10/topics\" xmlns:ter=\"http://www.onvif.org/ver10/error\" \
         xmlns:xs=\"http://www.w3.org/2001/XMLSchema\">\
         <s:Header>{header}</s:Header><s:Body>{body}</s:Body></s:Envelope>",
        xml::SOAP12
    )
}

/// WS-Addressing reply headers, for requests that carry such headers.
fn addressing(doc: &Document<'_>) -> String {
    let mut out = String::new();
    let Some(header) = xml::soap_part(doc, "Header") else { return out };
    if let Some(action) = child_text(header, "Action") {
        let action = action.strip_suffix("Request").unwrap_or(action);
        let _ = write!(out, "<a:Action>{}Response</a:Action>", escape(action));
    }
    if let Some(id) = child_text(header, "MessageID") {
        let _ = write!(out, "<a:RelatesTo>{}</a:RelatesTo>", escape(id));
    }
    out
}

/// Everything needed to answer once the request document is gone.
enum Outcome {
    Reply(String),
    Pull { id: String, wait: Duration, limit: usize },
}

struct Request<'a> {
    app: &'a App,
    /// `http://host:port`
    base: String,
    /// Authority with an explicit port, as RTSP has another default than HTTP.
    authority: String,
    subscription: &'a str,
}

/// The `Host` header is client input that ends up in URLs.
fn authority(host: &str, config: &Config) -> String {
    let ok = !host.is_empty()
        && host.len() <= 255
        && host.bytes().all(|b| b.is_ascii_alphanumeric() || b"-._:[]".contains(&b));
    if !ok {
        return format!("{}:{}", config.bind, config.port);
    }
    let after_v6 = host.rfind(']').map_or(host, |i| &host[i..]);
    if after_v6.contains(':') { host.into() } else { format!("{host}:80") }
}

fn video_size(hub: &Hub) -> (u32, u32) {
    let params = hub.h264_params();
    let size = params.borrow().as_ref().map(|p| (p.width, p.height));
    size.or_else(|| hub.latest_jpeg().map(|j| (j.width, j.height)))
        .filter(|s| s.0 > 0 && s.1 > 0)
        .unwrap_or((1280, 720))
}

fn source_config((w, h): (u32, u32), tag: &str) -> String {
    format!(
        "<{tag} token=\"{SOURCE_CONFIG}\"><tt:Name>Camera</tt:Name><tt:UseCount>1</tt:UseCount>\
         <tt:SourceToken>{SOURCE}</tt:SourceToken><tt:Bounds x=\"0\" y=\"0\" width=\"{w}\" height=\"{h}\"/></{tag}>"
    )
}

fn encoder_config((w, h): (u32, u32), tag: &str) -> String {
    format!(
        "<{tag} token=\"{ENCODER}\"><tt:Name>H.264</tt:Name><tt:UseCount>1</tt:UseCount><tt:Encoding>H264</tt:Encoding>\
         <tt:Resolution><tt:Width>{w}</tt:Width><tt:Height>{h}</tt:Height></tt:Resolution><tt:Quality>5</tt:Quality>\
         <tt:RateControl><tt:FrameRateLimit>30</tt:FrameRateLimit><tt:EncodingInterval>1</tt:EncodingInterval>\
         <tt:BitrateLimit>4096</tt:BitrateLimit></tt:RateControl>\
         <tt:H264><tt:GovLength>30</tt:GovLength><tt:H264Profile>Main</tt:H264Profile></tt:H264>\
         <tt:Multicast><tt:Address><tt:Type>IPv4</tt:Type><tt:IPv4Address>0.0.0.0</tt:IPv4Address></tt:Address>\
         <tt:Port>0</tt:Port><tt:TTL>0</tt:TTL><tt:AutoStart>false</tt:AutoStart></tt:Multicast>\
         <tt:SessionTimeout>PT60S</tt:SessionTimeout></{tag}>"
    )
}

fn profile(size: (u32, u32), tag: &str) -> String {
    format!(
        "<{tag} token=\"{PROFILE}\" fixed=\"true\"><tt:Name>Main</tt:Name>{}{}</{tag}>",
        source_config(size, "tt:VideoSourceConfiguration"),
        encoder_config(size, "tt:VideoEncoderConfiguration")
    )
}

/// Whether a subscription filter lets motion events through. Prefixes are ignored
/// and a trailing `//.` includes everything below.
fn wants_motion(filter: Option<Node<'_, '_>>) -> bool {
    let Some(topics) = filter.and_then(|f| child_text(f, "TopicExpression")).filter(|t| !t.is_empty()) else {
        return true;
    };
    topics.split('|').any(|topic| {
        let topic = topic.trim();
        let (path, below) = match topic.strip_suffix("//.") {
            Some(p) => (p, true),
            None => (topic, false),
        };
        let mut have = MOTION_TOPIC.split('/');
        let matches = path.split('/').all(|part| {
            let name = part.rsplit(':').next().unwrap_or(part);
            have.next().is_some_and(|h| name == h || name == "*")
        });
        matches && (below || have.next().is_none())
    })
}

/// Relative or absolute termination time.
fn lifetime(value: Option<&str>) -> Result<Duration, Fault> {
    let Some(v) = value.filter(|v| !v.is_empty()) else { return Ok(events::DEFAULT_LIFE) };
    if let Some(d) = xml::parse_duration(v) {
        return Ok(d);
    }
    let end =
        xml::parse_time(v).ok_or_else(|| invalid("InvalidTerminationTime", "Invalid termination time"))?;
    // In the past only if the clocks differ; the client then renews early.
    Ok(Duration::from_secs((end - unix_now()).max(60) as u64))
}

fn times(left: Duration, prefix: &str) -> String {
    let now = unix_now();
    let end = format_time(now + left.as_secs() as i64);
    let now = format_time(now);
    // The WSDL orders them differently in the two services.
    if prefix == "tev" {
        format!("<tev:CurrentTime>{now}</tev:CurrentTime><tev:TerminationTime>{end}</tev:TerminationTime>")
    } else {
        format!(
            "<wsnt:TerminationTime>{end}</wsnt:TerminationTime><wsnt:CurrentTime>{now}</wsnt:CurrentTime>"
        )
    }
}

fn notification(m: &Motion) -> String {
    format!(
        "<wsnt:NotificationMessage>\
         <wsnt:Topic Dialect=\"http://www.onvif.org/ver10/tev/topicExpression/ConcreteSet\">tns1:{MOTION_TOPIC}</wsnt:Topic>\
         <wsnt:Message><tt:Message UtcTime=\"{}\" PropertyOperation=\"{}\"><tt:Source>\
         <tt:SimpleItem Name=\"VideoSourceConfigurationToken\" Value=\"{SOURCE_CONFIG}\"/>\
         <tt:SimpleItem Name=\"VideoAnalyticsConfigurationToken\" Value=\"motion\"/>\
         <tt:SimpleItem Name=\"Rule\" Value=\"Motion\"/></tt:Source>\
         <tt:Data><tt:SimpleItem Name=\"IsMotion\" Value=\"{}\"/></tt:Data></tt:Message></wsnt:Message>\
         </wsnt:NotificationMessage>",
        format_time(m.unix),
        if m.initial { "Initialized" } else { "Changed" },
        m.active
    )
}

fn pulled((messages, left): Pulled) -> String {
    let mut out = format!("<tev:PullMessagesResponse>{}", times(left, "tev"));
    messages.iter().for_each(|m| out.push_str(&notification(m)));
    out.push_str("</tev:PullMessagesResponse>");
    out
}

const EVENT_PROPERTIES: &str = "<tev:GetEventPropertiesResponse>\
    <tev:TopicNamespaceLocation>http://www.onvif.org/onvif/ver10/topics/topicns.xml</tev:TopicNamespaceLocation>\
    <wsnt:FixedTopicSet>true</wsnt:FixedTopicSet><wstop:TopicSet><tns1:RuleEngine><CellMotionDetector>\
    <Motion wstop:topic=\"true\"><tt:MessageDescription IsProperty=\"true\"><tt:Source>\
    <tt:SimpleItemDescription Name=\"VideoSourceConfigurationToken\" Type=\"tt:ReferenceToken\"/>\
    <tt:SimpleItemDescription Name=\"VideoAnalyticsConfigurationToken\" Type=\"tt:ReferenceToken\"/>\
    <tt:SimpleItemDescription Name=\"Rule\" Type=\"xs:string\"/></tt:Source>\
    <tt:Data><tt:SimpleItemDescription Name=\"IsMotion\" Type=\"xs:boolean\"/></tt:Data></tt:MessageDescription>\
    </Motion></CellMotionDetector></tns1:RuleEngine></wstop:TopicSet>\
    <wsnt:TopicExpressionDialect>http://www.onvif.org/ver10/tev/topicExpression/ConcreteSet</wsnt:TopicExpressionDialect>\
    <wsnt:TopicExpressionDialect>http://docs.oasis-open.org/wsn/t-1/TopicExpression/Concrete</wsnt:TopicExpressionDialect>\
    <tev:MessageContentFilterDialect>http://www.onvif.org/ver10/tev/messageContentFilter/ItemFilter</tev:MessageContentFilterDialect>\
    <tev:MessageContentSchemaLocation>http://www.onvif.org/onvif/ver10/schema/onvif.xsd</tev:MessageContentSchemaLocation>\
    </tev:GetEventPropertiesResponse>";

const DEVICE_CAPABILITIES: &str = "<tds:Capabilities><tds:Network IPFilter=\"false\" ZeroConfiguration=\"false\" \
    IPVersion6=\"false\" DynDNS=\"false\"/><tds:Security UsernameToken=\"true\" HttpDigest=\"false\" TLS1.2=\"false\"/>\
    <tds:System DiscoveryResolve=\"true\" DiscoveryBye=\"true\" RemoteDiscovery=\"false\" SystemBackup=\"false\" \
    SystemLogging=\"false\" FirmwareUpgrade=\"false\"/></tds:Capabilities>";
const MEDIA_CAPABILITIES: &str = "<trt:Capabilities SnapshotUri=\"true\" Rotation=\"false\" VideoSourceMode=\"false\" OSD=\"false\">\
    <trt:ProfileCapabilities MaximumNumberOfProfiles=\"1\"/>\
    <trt:StreamingCapabilities RTPMulticast=\"false\" RTP_TCP=\"true\" RTP_RTSP_TCP=\"true\"/></trt:Capabilities>";
const EVENT_CAPABILITIES: &str = "<tev:Capabilities WSSubscriptionPolicySupport=\"false\" WSPullPointSupport=\"true\" \
    WSPausableSubscriptionManagerInterfaceSupport=\"false\" MaxNotificationProducers=\"0\" MaxPullPoints=\"16\"/>";

impl Request<'_> {
    fn service(&self, name: &str) -> String {
        format!("{}/onvif/{name}_service", self.base)
    }

    fn device(&self, op: &str, args: Node<'_, '_>) -> Result<String, Fault> {
        let config = &self.app.config;
        let id = Identity::new(config);
        Ok(match op {
            "GetSystemDateAndTime" => {
                let c = xml::civil(unix_now());
                let time = format!(
                    "<tt:Time><tt:Hour>{}</tt:Hour><tt:Minute>{}</tt:Minute><tt:Second>{}</tt:Second></tt:Time>\
                     <tt:Date><tt:Year>{}</tt:Year><tt:Month>{}</tt:Month><tt:Day>{}</tt:Day></tt:Date>",
                    c.hour, c.minute, c.second, c.year, c.month, c.day
                );
                // With "Manual" Home Assistant would try to set the clock.
                format!(
                    "<tds:SystemDateAndTime><tt:DateTimeType>NTP</tt:DateTimeType>\
                     <tt:DaylightSavings>false</tt:DaylightSavings><tt:TimeZone><tt:TZ>UTC0</tt:TZ></tt:TimeZone>\
                     <tt:UTCDateTime>{time}</tt:UTCDateTime><tt:LocalDateTime>{time}</tt:LocalDateTime>\
                     </tds:SystemDateAndTime>"
                )
            }
            "GetCapabilities" => {
                let categories: Vec<_> = args
                    .children()
                    .filter(|n| n.tag_name().name() == "Category")
                    .filter_map(|n| n.text().map(str::trim))
                    .collect();
                let want = |c: &str| categories.is_empty() || categories.iter().any(|x| *x == "All" || *x == c);
                let mut out = String::from("<tds:Capabilities>");
                if want("Device") {
                    let _ = write!(
                        out,
                        "<tt:Device><tt:XAddr>{}</tt:XAddr><tt:System><tt:DiscoveryResolve>true</tt:DiscoveryResolve>\
                         <tt:DiscoveryBye>true</tt:DiscoveryBye><tt:RemoteDiscovery>false</tt:RemoteDiscovery>\
                         <tt:SystemBackup>false</tt:SystemBackup><tt:SystemLogging>false</tt:SystemLogging>\
                         <tt:FirmwareUpgrade>false</tt:FirmwareUpgrade><tt:SupportedVersions><tt:Major>2</tt:Major>\
                         <tt:Minor>40</tt:Minor></tt:SupportedVersions></tt:System></tt:Device>",
                        self.service("device")
                    );
                }
                if want("Events") {
                    let _ = write!(
                        out,
                        "<tt:Events><tt:XAddr>{}</tt:XAddr>\
                         <tt:WSSubscriptionPolicySupport>false</tt:WSSubscriptionPolicySupport>\
                         <tt:WSPullPointSupport>true</tt:WSPullPointSupport>\
                         <tt:WSPausableSubscriptionManagerInterfaceSupport>false</tt:WSPausableSubscriptionManagerInterfaceSupport>\
                         </tt:Events>",
                        self.service("event")
                    );
                }
                if want("Media") {
                    let _ = write!(
                        out,
                        "<tt:Media><tt:XAddr>{}</tt:XAddr><tt:StreamingCapabilities>\
                         <tt:RTPMulticast>false</tt:RTPMulticast><tt:RTP_TCP>true</tt:RTP_TCP>\
                         <tt:RTP_RTSP_TCP>true</tt:RTP_RTSP_TCP></tt:StreamingCapabilities></tt:Media>",
                        self.service("media")
                    );
                }
                if out.ends_with("<tds:Capabilities>") {
                    return Err(Fault {
                        receiver: true,
                        code: "ActionNotSupported",
                        detail: Some("NoSuchService"),
                        reason: "This service is not implemented",
                    });
                }
                out + "</tds:Capabilities>"
            }
            "GetServices" => {
                let detailed = matches!(child_text(args, "IncludeCapability"), Some("true" | "1"));
                [
                    (DEVICE_NS, "device", DEVICE_CAPABILITIES),
                    (MEDIA_NS, "media", MEDIA_CAPABILITIES),
                    (EVENTS_NS, "event", EVENT_CAPABILITIES),
                ]
                .map(|(ns, name, caps)| {
                    format!(
                        "<tds:Service><tds:Namespace>{ns}</tds:Namespace><tds:XAddr>{}</tds:XAddr>{}\
                         <tds:Version><tt:Major>2</tt:Major><tt:Minor>40</tt:Minor></tds:Version></tds:Service>",
                        self.service(name),
                        if detailed { format!("<tds:Capabilities>{caps}</tds:Capabilities>") } else { String::new() }
                    )
                })
                .concat()
            }
            "GetServiceCapabilities" => DEVICE_CAPABILITIES.into(),
            "GetWsdlUrl" => "<tds:WsdlUrl>https://www.onvif.org/</tds:WsdlUrl>".into(),
            "GetDeviceInformation" => format!(
                "<tds:Manufacturer>{MANUFACTURER}</tds:Manufacturer><tds:Model>{MODEL}</tds:Model>\
                 <tds:FirmwareVersion>{VERSION}</tds:FirmwareVersion><tds:SerialNumber>{}</tds:SerialNumber>\
                 <tds:HardwareId>{MODEL}</tds:HardwareId>",
                id.serial()
            ),
            "GetNetworkInterfaces" => format!(
                "<tds:NetworkInterfaces token=\"net\"><tt:Enabled>true</tt:Enabled><tt:Info><tt:Name>net</tt:Name>\
                 <tt:HwAddress>{}</tt:HwAddress><tt:MTU>1500</tt:MTU></tt:Info></tds:NetworkInterfaces>",
                id.mac
            ),
            "GetNetworkProtocols" => ["HTTP", "RTSP"]
                .map(|p| {
                    format!(
                        "<tds:NetworkProtocols><tt:Name>{p}</tt:Name><tt:Enabled>true</tt:Enabled>\
                         <tt:Port>{}</tt:Port></tds:NetworkProtocols>",
                        config.port
                    )
                })
                .concat(),
            "GetHostname" => format!(
                "<tds:HostnameInformation><tt:FromDHCP>false</tt:FromDHCP><tt:Name>open-ipcam-{}</tt:Name>\
                 </tds:HostnameInformation>",
                id.serial()
            ),
            "GetScopes" => scopes(config, &id)
                .iter()
                .map(|s| {
                    format!(
                        "<tds:Scopes><tt:ScopeDef>Fixed</tt:ScopeDef><tt:ScopeItem>{}</tt:ScopeItem></tds:Scopes>",
                        escape(s)
                    )
                })
                .collect(),
            "GetDiscoveryMode" => "<tds:DiscoveryMode>Discoverable</tds:DiscoveryMode>".into(),
            "GetEndpointReference" => format!("<tds:GUID>urn:uuid:{}</tds:GUID>", id.uuid),
            _ => return Err(NOT_IMPLEMENTED),
        })
    }

    fn media(&self, op: &str, args: Node<'_, '_>) -> Result<String, Fault> {
        let size = video_size(&self.app.hub);
        let expect = |name: &str, token: &str| match child_text(args, name) {
            Some(t) if t == token => Ok(()),
            _ if name == "ProfileToken" => Err(invalid("NoProfile", "There is no such profile")),
            _ => Err(invalid("NoConfig", "There is no such configuration")),
        };
        let uri = |uri: String| {
            format!(
                "<trt:MediaUri><tt:Uri>{uri}</tt:Uri><tt:InvalidAfterConnect>false</tt:InvalidAfterConnect>\
                 <tt:InvalidAfterReboot>false</tt:InvalidAfterReboot><tt:Timeout>PT0S</tt:Timeout></trt:MediaUri>"
            )
        };
        Ok(match op {
            "GetServiceCapabilities" => MEDIA_CAPABILITIES.into(),
            "GetProfiles" => profile(size, "trt:Profiles"),
            "GetProfile" => {
                expect("ProfileToken", PROFILE)?;
                profile(size, "trt:Profile")
            }
            "GetStreamUri" => {
                expect("ProfileToken", PROFILE)?;
                if child(args, "StreamSetup").and_then(|s| child_text(s, "Stream")) == Some("RTP-Multicast") {
                    return Err(invalid("InvalidStreamSetup", "Multicast is not available"));
                }
                uri(format!("rtsp://{}/h264_aac.sdp", self.authority))
            }
            "GetSnapshotUri" => {
                expect("ProfileToken", PROFILE)?;
                uri(format!("{}/shot.jpg", self.base))
            }
            "GetVideoSources" => format!(
                "<trt:VideoSources token=\"{SOURCE}\"><tt:Framerate>30</tt:Framerate><tt:Resolution>\
                 <tt:Width>{}</tt:Width><tt:Height>{}</tt:Height></tt:Resolution></trt:VideoSources>",
                size.0, size.1
            ),
            "GetVideoSourceConfigurations" | "GetCompatibleVideoSourceConfigurations" => {
                source_config(size, "trt:Configurations")
            }
            "GetVideoSourceConfiguration" => {
                expect("ConfigurationToken", SOURCE_CONFIG)?;
                source_config(size, "trt:Configuration")
            }
            "GetVideoEncoderConfigurations" | "GetCompatibleVideoEncoderConfigurations" => {
                encoder_config(size, "trt:Configurations")
            }
            "GetVideoEncoderConfiguration" => {
                expect("ConfigurationToken", ENCODER)?;
                encoder_config(size, "trt:Configuration")
            }
            "GetVideoEncoderConfigurationOptions" => format!(
                "<trt:Options><tt:QualityRange><tt:Min>5</tt:Min><tt:Max>5</tt:Max></tt:QualityRange><tt:H264>\
                 <tt:ResolutionsAvailable><tt:Width>{}</tt:Width><tt:Height>{}</tt:Height></tt:ResolutionsAvailable>\
                 <tt:GovLengthRange><tt:Min>30</tt:Min><tt:Max>30</tt:Max></tt:GovLengthRange>\
                 <tt:FrameRateRange><tt:Min>1</tt:Min><tt:Max>30</tt:Max></tt:FrameRateRange>\
                 <tt:EncodingIntervalRange><tt:Min>1</tt:Min><tt:Max>1</tt:Max></tt:EncodingIntervalRange>\
                 <tt:H264ProfilesSupported>Main</tt:H264ProfilesSupported></tt:H264></trt:Options>",
                size.0, size.1
            ),
            // Sound is part of the stream but not described here.
            "GetAudioSources"
            | "GetAudioSourceConfigurations"
            | "GetAudioEncoderConfigurations"
            | "GetMetadataConfigurations"
            | "GetVideoAnalyticsConfigurations" => String::new(),
            _ => return Err(NOT_IMPLEMENTED),
        })
    }

    fn events(&self, onvif: &Onvif, op: &str, args: Node<'_, '_>) -> Result<Outcome, Fault> {
        let id = self.subscription;
        Ok(Outcome::Reply(match op {
            "GetServiceCapabilities" => {
                format!(
                    "<tev:GetServiceCapabilitiesResponse>{EVENT_CAPABILITIES}</tev:GetServiceCapabilitiesResponse>"
                )
            }
            "GetEventProperties" => EVENT_PROPERTIES.into(),
            "CreatePullPointSubscription" => {
                let life = lifetime(child_text(args, "InitialTerminationTime"))?;
                let id = random_uuid();
                let left = onvif
                    .events
                    .create(&self.app.state, id.clone(), life, wants_motion(child(args, "Filter")))
                    .ok_or(Fault {
                        receiver: true,
                        code: "Action",
                        detail: Some("MaxPullPoints"),
                        reason: "Too many subscriptions",
                    })?;
                format!(
                    "<tev:CreatePullPointSubscriptionResponse><tev:SubscriptionReference><a:Address>{}{SUBSCRIPTION_PATH}{id}\
                     </a:Address></tev:SubscriptionReference>{}</tev:CreatePullPointSubscriptionResponse>",
                    self.base,
                    // These two elements belong to wsnt, in the order of tev.
                    times(left, "tev").replace("tev:", "wsnt:")
                )
            }
            "PullMessages" => {
                let wait = child_text(args, "Timeout").and_then(xml::parse_duration).unwrap_or_default();
                let limit = child_text(args, "MessageLimit").and_then(|l| l.parse().ok()).unwrap_or(MAX_PULL);
                return Ok(Outcome::Pull { id: id.into(), wait, limit: limit.min(MAX_PULL) });
            }
            "SetSynchronizationPoint" => {
                onvif.events.synchronize(id).ok_or_else(no_subscription)?;
                "<tev:SetSynchronizationPointResponse/>".into()
            }
            "Renew" => {
                let life = lifetime(child_text(args, "TerminationTime"))?;
                let left = onvif.events.renew(id, life).ok_or_else(no_subscription)?;
                format!("<wsnt:RenewResponse>{}</wsnt:RenewResponse>", times(left, "wsnt"))
            }
            "Unsubscribe" => {
                onvif.events.remove(id).ok_or_else(no_subscription)?;
                "<wsnt:UnsubscribeResponse/>".into()
            }
            _ => return Err(NOT_IMPLEMENTED),
        }))
    }
}

/// Operations ONVIF puts in the PRE_AUTH class. Clients need them to find the
/// services and to set their clock before they can sign anything.
fn is_public(ns: &str, op: &str) -> bool {
    ns == DEVICE_NS
        && matches!(
            op,
            "GetSystemDateAndTime"
                | "GetCapabilities"
                | "GetServices"
                | "GetServiceCapabilities"
                | "GetHostname"
                | "GetWsdlUrl"
                | "GetEndpointReference"
        )
}

impl Onvif {
    pub fn new() -> Self {
        Self::default()
    }

    /// Handles `POST /onvif/...`. Does its own authentication (WS-Security
    /// UsernameToken); `http_authed` is true when valid HTTP credentials came along.
    /// `host` is the authority the client used, for building URLs. May wait (PullMessages).
    pub async fn handle(
        &self,
        app: &App,
        peer: IpAddr,
        path: &str,
        host: &str,
        http_authed: bool,
        body: &[u8],
    ) -> SoapReply {
        let done = match self.prepare(app, peer, path, host, http_authed, body) {
            Err(fault) => Err(fault),
            Ok((header, Outcome::Reply(body))) => Ok((header, body)),
            Ok((header, Outcome::Pull { id, wait, limit })) => self
                .events
                .pull(&app.state, &id, wait, limit)
                .await
                .map(|p| (header, pulled(p)))
                .ok_or_else(no_subscription),
        };
        match done {
            Ok((header, body)) => SoapReply { status: 200, body: envelope(&header, &body) },
            Err(fault) => fault.reply(),
        }
    }

    fn prepare(
        &self,
        app: &App,
        peer: IpAddr,
        path: &str,
        host: &str,
        http_authed: bool,
        body: &[u8],
    ) -> Result<(String, Outcome), Fault> {
        let doc = xml::parse(body).ok_or(MALFORMED)?;
        let args = xml::soap_part(&doc, "Body")
            .and_then(|b| b.children().find(Node::is_element))
            .ok_or(MALFORMED)?;
        let (ns, op) = (args.tag_name().namespace().unwrap_or(""), args.tag_name().name());
        if app.config.auth_enabled() && !http_authed && !is_public(ns, op) {
            let login = app.logins.attempt(peer, || match self.auth.check(&app.config, &doc) {
                Ok(()) => Some(true),
                Err(reason) => {
                    if reason == auth::STALE {
                        // Otherwise the user only sees a wrong password.
                        tracing::warn!(%peer, "ONVIF login refused: {reason}");
                    } else {
                        tracing::debug!(reason, "ONVIF request refused");
                    }
                    // Old or repeated tokens are no guesses.
                    (reason == auth::WRONG).then_some(false)
                }
            });
            match login {
                Login::Ok => {}
                Login::Braked => return Err(BUSY),
                Login::Missing | Login::Wrong => return Err(NOT_AUTHORIZED),
            }
        }
        let authority = authority(host, &app.config);
        let path = path.split('?').next().unwrap_or("");
        let request = Request {
            app,
            base: format!("http://{authority}"),
            authority,
            subscription: path.strip_prefix(SUBSCRIPTION_PATH).unwrap_or(""),
        };
        let wrap = |prefix: &str, inner: String| {
            Outcome::Reply(format!("<{prefix}:{op}Response>{inner}</{prefix}:{op}Response>"))
        };
        let outcome = match ns {
            DEVICE_NS => wrap("tds", request.device(op, args)?),
            MEDIA_NS => wrap("trt", request.media(op, args)?),
            EVENTS_NS | WSNT_NS => request.events(self, op, args)?,
            _ => return Err(NOT_IMPLEMENTED),
        };
        Ok((addressing(&doc), outcome))
    }
}

#[cfg(test)]
mod tests;
