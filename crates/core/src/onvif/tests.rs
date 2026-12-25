use super::*;
use crate::{Command, Device, State, record::Recorder};
use base64::{Engine, engine::general_purpose::STANDARD};
use std::sync::Arc;

const PEER: std::net::IpAddr = std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST);

struct NoDevice;
impl Device for NoDevice {
    fn command(&self, _: &Command) -> Result<(), String> {
        Ok(())
    }
}

fn app(password: &str) -> App {
    let config = Config {
        name: "Küche & <Flur>".into(),
        username: if password.is_empty() { String::new() } else { "admin".into() },
        password: password.into(),
        device_id: "0f8fad5b-d9cb-469f-a165-70867728950e".into(),
        ..Config::default()
    };
    let (hub, state) = (Arc::new(Hub::new()), Arc::new(State::default()));
    let recorder = Recorder::new(&config, hub.clone(), state.clone());
    App {
        config,
        hub,
        state,
        device: Arc::new(NoDevice),
        recorder,
        onvif: Onvif::new(),
        tls: None,
        logins: Default::default(),
    }
}

fn soap(header: &str, body: &str) -> String {
    format!(
        "<s:Envelope xmlns:s=\"{}\" xmlns:d=\"{DEVICE_NS}\" xmlns:m=\"{MEDIA_NS}\" xmlns:e=\"{EVENTS_NS}\" \
         xmlns:n=\"{WSNT_NS}\"><s:Header>{header}</s:Header><s:Body>{body}</s:Body></s:Envelope>",
        xml::SOAP12
    )
}

async fn send(app: &App, path: &str, header: &str, body: &str) -> SoapReply {
    let r = app.onvif.handle(app, PEER, path, "cam.local:8080", false, soap(header, body).as_bytes()).await;
    assert!(xml::parse(r.body.as_bytes()).is_some(), "invalid XML: {}", r.body);
    r
}

fn token(user: &str, password: &str, nonce: &[u8], created: &str) -> String {
    let digest = Sha1::new().chain_update(nonce).chain_update(created).chain_update(password).finalize();
    format!(
        "<w:Security xmlns:w=\"urn:w\"><w:UsernameToken><w:Username>{user}</w:Username>\
         <w:Password Type=\"urn:x#PasswordDigest\">{}</w:Password><w:Nonce>{}</w:Nonce>\
         <w:Created>{created}</w:Created></w:UsernameToken></w:Security>",
        STANDARD.encode(digest),
        STANDARD.encode(nonce)
    )
}

#[tokio::test]
async fn authentication() {
    let app = app("s3cret");
    let info = "<d:GetDeviceInformation/>";
    for public in ["<d:GetSystemDateAndTime/>", "<d:GetCapabilities/>", "<d:GetServices/>"] {
        assert_eq!(send(&app, "/onvif/device_service", "", public).await.status, 200);
    }
    // The camera's clock being years behind must not matter.
    let ahead = &*format_time(unix_now() + 100_000_000);
    let good = token("admin", "s3cret", b"n1", ahead);
    assert_eq!(send(&app, "/", &good, info).await.status, 200);
    for bad in [
        String::new(),
        good,
        // Recorded in the past; correct, but anything could be in the body.
        token("admin", "s3cret", b"n4", &format_time(unix_now() - 3600)),
        token("admin", "wrong", b"n2", ahead),
        token("root", "s3cret", b"n3", ahead),
        token("admin", "s3cret", b"", ahead),
        "<w:Security xmlns:w=\"urn:w\"><w:UsernameToken><w:Username>admin</w:Username></w:UsernameToken></w:Security>".into(),
    ] {
        let r = send(&app, "/", &bad, info).await;
        assert!(r.status == 400 && r.body.contains("ter:NotAuthorized"), "{bad}");
    }
    let text = "<w:Security xmlns:w=\"urn:w\"><w:UsernameToken><w:Username>admin</w:Username>\
                <w:Password>s3cret</w:Password></w:UsernameToken></w:Security>";
    assert_eq!(send(&app, "/", text, info).await.status, 200);
    let r = app.onvif.handle(&app, PEER, "/", "h", true, soap("", info).as_bytes()).await;
    assert_eq!(r.status, 200);
}

#[tokio::test]
async fn faults_never_look_like_wrong_passwords() {
    let app = app("");
    for (body, code) in [
        ("<d:SystemReboot/>", "ActionNotSupported"),
        ("<n:Subscribe/>", "ActionNotSupported"),
        ("<x xmlns=\"http://www.onvif.org/ver20/ptz/wsdl\"/>", "ActionNotSupported"),
        ("<d:GetCapabilities><d:Category>PTZ</d:Category></d:GetCapabilities>", "NoSuchService"),
        ("<m:GetStreamUri><m:ProfileToken>x</m:ProfileToken></m:GetStreamUri>", "NoProfile"),
        ("<e:PullMessages/>", "InvalidSubscription"),
        ("<n:Renew/>", "InvalidSubscription"),
        ("", "WellFormed"),
    ] {
        let r = send(&app, "/onvif/subscription/none", "", body).await;
        assert!(r.status >= 400 && r.body.contains(code), "{body}: {}", r.body);
        assert!(!r.body.to_lowercase().contains("auth"), "{}", r.body);
    }
    for garbage in [&b""[..], b"<", b"\xff", b"<a/>"] {
        assert_eq!(app.onvif.handle(&app, PEER, "", "", false, garbage).await.status, 400);
    }
}

#[tokio::test]
async fn urls_use_the_address_of_the_client() {
    let app = app("");
    let body = soap("", "<m:GetStreamUri><m:ProfileToken>main</m:ProfileToken></m:GetStreamUri>");
    for (host, uri) in [
        ("192.168.1.5:8080", "rtsp://192.168.1.5:8080/h264_aac.sdp"),
        ("cam", "rtsp://cam:80/h264_aac.sdp"),
        ("[fe80::1]:81", "rtsp://[fe80::1]:81/h264_aac.sdp"),
        ("[fe80::1]", "rtsp://[fe80::1]:80/h264_aac.sdp"),
        ("a\"><b", "rtsp://0.0.0.0:8080/h264_aac.sdp"),
    ] {
        let r = app.onvif.handle(&app, PEER, "/onvif/media_service", host, false, body.as_bytes()).await;
        assert!(r.body.contains(&format!("<tt:Uri>{uri}</tt:Uri>")), "{}", r.body);
    }
}

#[tokio::test]
async fn subscription_through_soap() {
    let app = app("");
    let create = "<e:CreatePullPointSubscription><e:InitialTerminationTime>PT600S</e:InitialTerminationTime>\
                  </e:CreatePullPointSubscription>";
    let r = send(&app, "/onvif/event_service", "", create).await;
    let address = r.body.split("<a:Address>").nth(1).unwrap().split("</a:Address>").next().unwrap().trim();
    let path = address.strip_prefix("http://cam.local:8080").unwrap();
    app.state.set_sensor("motion_active", "", 1.0);
    let pull =
        "<e:PullMessages><e:Timeout>PT5S</e:Timeout><e:MessageLimit>10</e:MessageLimit></e:PullMessages>";
    let r = send(&app, path, "", pull).await;
    assert!(
        r.body.contains("Name=\"IsMotion\" Value=\"true\"") && r.body.contains("Initialized"),
        "{}",
        r.body
    );
    assert_eq!(send(&app, path, "", "<n:Renew/>").await.status, 200);
    assert_eq!(send(&app, path, "", "<n:Unsubscribe/>").await.status, 200);
    assert_eq!(send(&app, path, "", pull).await.status, 400);
}

#[test]
fn topic_filters() {
    let check = |topic: &str| {
        let text = format!("<Filter><TopicExpression>{topic}</TopicExpression></Filter>");
        wants_motion(Some(Document::parse(&text).unwrap().root_element()))
    };
    for yes in [
        "",
        "tns1:RuleEngine//.",
        "tns1:RuleEngine/CellMotionDetector/Motion",
        "a:X | tns1:RuleEngine/*/Motion",
    ] {
        assert!(check(yes), "{yes}");
    }
    for no in ["tns1:RuleEngine", "tns1:VideoSource//.", "tns1:RuleEngine/CellMotionDetector/Motion/More"] {
        assert!(!check(no), "{no}");
    }
    assert!(wants_motion(None));
}

#[test]
fn identity_is_stable() {
    let id = |device_id: &str| Identity::new(&Config { device_id: device_id.into(), ..Config::default() });
    assert_eq!(id("a").mac, id("a").mac);
    assert_ne!(id("a").mac, id("b").mac);
    let first = u8::from_str_radix(&id("a").mac[..2], 16).unwrap();
    assert_eq!(first & 3, 2, "locally administered unicast");
    assert_eq!(id("0F8FAD5B-D9CB-469F-A165-70867728950E").uuid, "0f8fad5b-d9cb-469f-a165-70867728950e");
    assert_eq!(id("a").uuid.len(), 36);
}
