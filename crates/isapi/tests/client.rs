//! Клієнт ISAPI проти локального HTTP-сервера, що поводиться як реєстратор:
//! виклик Digest, застарілий nonce, невірний пароль, помилки, таймаут, канали.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use hikview_isapi::auth::{self, Challenge};
use hikview_isapi::{ChannelKind, Client, Config, IsapiError};

const USER: &str = "admin";
const PASS: &str = "test-pass";
const REALM: &str = "Test Recorder";
const NS: &str = r#"version="2.0" xmlns="http://www.hikvision.com/ver20/XMLSchema""#;

/// Запит, як його побачив сервер.
#[derive(Debug, Clone)]
struct Request {
    method: String,
    path: String,
    authorization: Option<String>,
    body: String,
}

/// Відповідь: код, додаткові заголовки, тіло.
struct Reply {
    status: u16,
    headers: Vec<String>,
    body: String,
}

impl Reply {
    fn xml(body: impl Into<String>) -> Self {
        Self {
            status: 200,
            headers: Vec::new(),
            body: body.into(),
        }
    }
    fn status(status: u16, body: impl Into<String>) -> Self {
        Self {
            status,
            headers: Vec::new(),
            body: body.into(),
        }
    }
}

type Handler = dyn Fn(&Request) -> Option<Reply> + Send + Sync;

/// Сервер: кожен запит — окреме з'єднання (`Connection: close`). Обробник повертає
/// `None`, щоб не відповідати зовсім (перевірка таймауту).
struct Server {
    port: u16,
    log: Arc<Mutex<Vec<Request>>>,
}

impl Server {
    fn start(handler: impl Fn(&Request) -> Option<Reply> + Send + Sync + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let log = Arc::new(Mutex::new(Vec::new()));
        let handler: Arc<Handler> = Arc::new(handler);
        let log2 = log.clone();
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { break };
                let handler = handler.clone();
                let log = log2.clone();
                thread::spawn(move || serve(stream, &*handler, &log));
            }
        });
        Self { port, log }
    }

    fn client(&self, password: &str) -> Client {
        let mut cfg = Config::new("127.0.0.1", USER, password);
        cfg.port = Some(self.port);
        cfg.timeout = Duration::from_millis(500);
        Client::new(cfg).unwrap()
    }

    fn requests(&self) -> Vec<Request> {
        self.log.lock().unwrap().clone()
    }
}

fn serve(stream: TcpStream, handler: &Handler, log: &Mutex<Vec<Request>>) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut line = String::new();
    if reader.read_line(&mut line).unwrap_or(0) == 0 {
        return;
    }
    let mut parts = line.split_whitespace();
    let method = parts.next().unwrap_or_default().to_string();
    let path = parts.next().unwrap_or_default().to_string();
    let mut authorization = None;
    let mut length = 0usize;
    loop {
        let mut h = String::new();
        if reader.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" {
            break;
        }
        let (name, value) = h.split_once(':').unwrap_or((&h, ""));
        let value = value.trim().to_string();
        match name.to_ascii_lowercase().as_str() {
            "authorization" => authorization = Some(value),
            "content-length" => length = value.parse().unwrap_or(0),
            _ => {}
        }
    }
    let mut body = vec![0; length];
    let _ = reader.read_exact(&mut body);
    let request = Request {
        method,
        path,
        authorization,
        body: String::from_utf8_lossy(&body).into_owned(),
    };
    log.lock().unwrap().push(request.clone());
    let Some(reply) = handler(&request) else {
        // Тримати з'єднання відкритим без відповіді.
        thread::sleep(Duration::from_secs(3));
        return;
    };
    let has = |name: &str| {
        reply
            .headers
            .iter()
            .any(|h| h.to_ascii_lowercase().starts_with(name))
    };
    let mut out = format!("HTTP/1.1 {} X\r\nConnection: close\r\n", reply.status);
    if !has("content-type:") {
        out.push_str("Content-Type: application/xml\r\n");
    }
    if !has("content-length:") {
        out.push_str(&format!("Content-Length: {}\r\n", reply.body.len()));
    }
    // X-Test-Hold: після відповіді тримати з'єднання відкритим (недоданий кінець тіла).
    let hold = has("x-test-hold:");
    for h in &reply.headers {
        out.push_str(h);
        out.push_str("\r\n");
    }
    out.push_str("\r\n");
    out.push_str(&reply.body);
    let mut stream = stream;
    let _ = stream.write_all(out.as_bytes());
    if hold {
        thread::sleep(Duration::from_secs(3));
    }
}

/// Значення параметра із заголовка Digest.
fn param(header: &str, name: &str) -> Option<String> {
    header.split(", ").find_map(|p| {
        let p = p.trim_start_matches("Digest ");
        let (k, v) = p.split_once('=')?;
        (k == name).then(|| v.trim_matches('"').to_string())
    })
}

fn challenge(nonce: &str, algorithm: Option<&str>) -> Challenge {
    Challenge {
        realm: REALM.into(),
        nonce: nonce.into(),
        qop: Some("auth".into()),
        opaque: None,
        algorithm: algorithm.map(str::to_string),
        stale: false,
    }
}

/// Чи правильна відповідь Digest для nonce (сервер перераховує її сам).
fn valid(req: &Request, nonce: &str, algorithm: Option<&str>) -> bool {
    let Some(h) = &req.authorization else {
        return false;
    };
    if param(h, "nonce").as_deref() != Some(nonce) {
        return false;
    }
    let nc = u32::from_str_radix(&param(h, "nc").unwrap_or_default(), 16).unwrap_or(0);
    let cnonce = param(h, "cnonce").unwrap_or_default();
    let expected = auth::digest_header(
        &challenge(nonce, algorithm),
        &req.method,
        &req.path,
        USER,
        PASS,
        nc,
        &cnonce,
    );
    param(&expected, "response") == param(h, "response")
}

fn unauthorized(nonce: &str, algorithm: Option<&str>, stale: bool) -> Reply {
    let alg = algorithm
        .map(|a| format!(", algorithm={a}"))
        .unwrap_or_default();
    Reply {
        status: 401,
        headers: vec![format!(
            r#"WWW-Authenticate: Digest qop="auth", realm="{REALM}", nonce="{nonce}", stale="{stale}"{alg}"#
        )],
        body: String::new(),
    }
}

fn device_info() -> String {
    format!(
        "<DeviceInfo {NS}><model>DS-TEST</model><firmwareVersion>V1.0</firmwareVersion>\
         <serialNumber>TEST0000001234</serialNumber><deviceType>NVR</deviceType></DeviceInfo>"
    )
}

/// Обробник «реєстратора» з Digest і заданими відповідями на шляхи.
fn recorder(
    algorithm: Option<&'static str>,
    route: impl Fn(&str) -> Reply + Send + Sync + 'static,
) -> impl Fn(&Request) -> Option<Reply> + Send + Sync + 'static {
    move |req| {
        Some(if valid(req, "n1", algorithm) {
            route(&req.path)
        } else {
            unauthorized("n1", algorithm, false)
        })
    }
}

#[test]
fn digest_md5_then_cached() {
    let server = Server::start(recorder(None, |_| Reply::xml(device_info())));
    let client = server.client(PASS);
    let info = client.device_info().unwrap();
    assert_eq!(info.model.as_deref(), Some("DS-TEST"));
    assert_eq!(client.auth_scheme().as_deref(), Some("Digest MD5"));
    // Другий виклик — одразу з автентифікацією, nc росте.
    client.device_info().unwrap();
    let reqs = server.requests();
    assert_eq!(reqs.len(), 3, "{reqs:?}");
    assert!(reqs[0].authorization.is_none());
    let nc = |i: usize| param(reqs[i].authorization.as_deref().unwrap(), "nc");
    assert_eq!(nc(1).as_deref(), Some("00000001"));
    assert_eq!(nc(2).as_deref(), Some("00000002"));
}

#[test]
fn digest_sha256() {
    let server = Server::start(recorder(Some("SHA-256"), |_| Reply::xml(device_info())));
    let client = server.client(PASS);
    client.device_info().unwrap();
    assert_eq!(client.auth_scheme().as_deref(), Some("Digest SHA-256"));
}

#[test]
fn wrong_password_makes_one_failed_attempt() {
    let server = Server::start(recorder(None, |_| Reply::xml(device_info())));
    let client = server.client("wrong");
    assert_eq!(client.device_info(), Err(IsapiError::Unauthorized));
    // Один запит без автентифікації і одна невдала спроба входу.
    assert_eq!(server.requests().len(), 2);
}

#[test]
fn repeated_wrong_password_calls_stay_at_one_attempt_each() {
    let server = Server::start(recorder(None, |_| Reply::xml(device_info())));
    let client = server.client("wrong");
    for _ in 0..3 {
        assert_eq!(client.device_info(), Err(IsapiError::Unauthorized));
    }
    let attempts = server
        .requests()
        .iter()
        .filter(|r| r.authorization.is_some())
        .count();
    assert_eq!(attempts, 3);
}

#[test]
fn basic_over_http_is_not_sent() {
    let server = Server::start(|req| {
        Some(if req.authorization.is_some() {
            Reply::xml(device_info())
        } else {
            Reply {
                status: 401,
                headers: vec![r#"WWW-Authenticate: Basic realm="r""#.into()],
                body: String::new(),
            }
        })
    });
    assert_eq!(
        server.client(PASS).device_info(),
        Err(IsapiError::InsecureBasic)
    );
    assert!(server.requests().iter().all(|r| r.authorization.is_none()));
}

#[test]
fn unsupported_auth_sends_no_password() {
    let server = Server::start(|_| {
        Some(Reply {
            status: 401,
            headers: vec![
                r#"WWW-Authenticate: Digest realm="r", nonce="n", algorithm=SHA-512-256"#.into(),
            ],
            body: String::new(),
        })
    });
    assert!(matches!(
        server.client(PASS).device_info(),
        Err(IsapiError::UnsupportedAuth(_))
    ));
    assert_eq!(server.requests().len(), 1);
}

#[test]
fn config_debug_hides_password() {
    let cfg = Config::new("h", USER, PASS);
    assert!(!format!("{cfg:?}").contains(PASS));
}

#[test]
fn stale_nonce_is_renewed() {
    // Перший nonce приймається один раз, далі сервер вимагає новий (stale=true).
    let used = Arc::new(Mutex::new(false));
    let server = Server::start(move |req| {
        let mut used = used.lock().unwrap();
        Some(if valid(req, "n1", None) && !*used {
            *used = true;
            Reply::xml(device_info())
        } else if valid(req, "n2", None) {
            Reply::xml(device_info())
        } else if *used {
            unauthorized("n2", None, true)
        } else {
            unauthorized("n1", None, false)
        })
    });
    let client = server.client(PASS);
    client.device_info().unwrap();
    client.device_info().unwrap();
    assert_eq!(server.requests().len(), 4);
}

#[test]
fn errors_from_status_codes() {
    let server = Server::start(recorder(None, |path| match path {
        "/ISAPI/System/deviceInfo" => Reply::status(
            500,
            format!(
                "<ResponseStatus {NS}><statusCode>6</statusCode>\
                 <statusString>Device Error</statusString><subStatusCode>deviceError</subStatusCode></ResponseStatus>"
            ),
        ),
        _ => Reply::status(404, "<html>not found</html>"),
    }));
    let client = server.client(PASS);
    assert_eq!(
        client.device_info(),
        Err(IsapiError::Http {
            status: 500,
            message: "deviceError (Device Error)".into()
        })
    );
    assert_eq!(
        client.xml_request::<hikview_isapi::DeviceInfo>(
            hikview_isapi::Method::GET,
            "/ISAPI/Nope?x=1",
            None
        ),
        Err(IsapiError::NotSupported("/ISAPI/Nope".into()))
    );
}

#[test]
fn bad_xml_is_reported() {
    let server = Server::start(recorder(None, |_| Reply::xml("<DeviceInfo><model>x")));
    assert!(matches!(
        server.client(PASS).device_info(),
        Err(IsapiError::Xml(_))
    ));
}

#[test]
fn timeout() {
    let server = Server::start(|_| None);
    let started = Instant::now();
    assert_eq!(
        server.client(PASS).device_info(),
        Err(IsapiError::Timeout(Duration::from_millis(500)))
    );
    assert!(started.elapsed() < Duration::from_secs(2));
}

#[test]
fn connection_refused() {
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let mut cfg = Config::new("127.0.0.1", USER, PASS);
    cfg.port = Some(port);
    assert!(matches!(
        Client::new(cfg).unwrap().device_info(),
        Err(IsapiError::Network(_))
    ));
}

fn not_supported() -> Reply {
    Reply::status(
        403,
        format!(
            "<ResponseStatus {NS}><statusCode>4</statusCode><statusString>Invalid Operation</statusString>\
             <subStatusCode>notSupport</subStatusCode></ResponseStatus>"
        ),
    )
}

#[test]
fn nvr_channels_with_status() {
    let server = Server::start(recorder(None, |path| match path {
        "/ISAPI/System/Video/inputs/channels" => not_supported(),
        "/ISAPI/ContentMgmt/InputProxy/channels" => Reply::xml(format!(
            "<InputProxyChannelList {NS}>\
             <InputProxyChannel><id>2</id><name>Двір</name></InputProxyChannel>\
             <InputProxyChannel><id>1</id><name></name></InputProxyChannel>\
             </InputProxyChannelList>"
        )),
        "/ISAPI/ContentMgmt/InputProxy/channels/status" => Reply::xml(format!(
            "<InputProxyChannelStatusList {NS}>\
             <InputProxyChannelStatus><id>1</id><online>true</online></InputProxyChannelStatus>\
             <InputProxyChannelStatus><id>2</id><online>false</online></InputProxyChannelStatus>\
             </InputProxyChannelStatusList>"
        )),
        _ => Reply::status(404, ""),
    }));
    let r = server.client(PASS).channels().unwrap();
    assert_eq!(r.sources, ["ContentMgmt/InputProxy/channels"]);
    assert_eq!(r.channels.len(), 2);
    assert_eq!(r.channels[0].id, 1);
    assert_eq!(r.channels[0].label(), "Канал 1");
    assert_eq!(r.channels[0].online, Some(true));
    assert_eq!(r.channels[1].label(), "Двір");
    assert_eq!(r.channels[1].kind, ChannelKind::Ip);
    assert_eq!(r.channels[1].online, Some(false));
}

#[test]
fn hybrid_dvr_channels() {
    let server = Server::start(recorder(None, |path| match path {
        "/ISAPI/System/Video/inputs/channels" => Reply::xml(format!(
            "<VideoInputChannelList {NS}>\
             <VideoInputChannel><id>1</id><name>Ворота</name><videoInputEnabled>true</videoInputEnabled>\
             <resDesc>1920*1080P25</resDesc></VideoInputChannel>\
             <VideoInputChannel><id>2</id><name>Camera 02</name><videoInputEnabled>true</videoInputEnabled>\
             <resDesc>NO VIDEO</resDesc></VideoInputChannel>\
             </VideoInputChannelList>"
        )),
        "/ISAPI/ContentMgmt/InputProxy/channels" => Reply::xml(format!(
            "<InputProxyChannelList {NS}><InputProxyChannel><id>33</id><name>IP</name>\
             <enable>false</enable></InputProxyChannel></InputProxyChannelList>"
        )),
        _ => not_supported(),
    }));
    let r = server.client(PASS).channels().unwrap();
    let ids: Vec<_> = r.channels.iter().map(|c| c.id).collect();
    assert_eq!(ids, [1, 2, 33]);
    assert_eq!(r.channels[0].online, Some(true));
    assert_eq!(r.channels[1].online, Some(false));
    assert_eq!(r.channels[0].kind, ChannelKind::Analog);
    assert!(!r.channels[2].enabled);
    // Стан IP-каналів недоступний — невідомо.
    assert_eq!(r.channels[2].online, None);
}

#[test]
fn streaming_channels_fallback() {
    let server = Server::start(recorder(None, |path| match path {
        "/ISAPI/Streaming/channels" => Reply::xml(format!(
            "<StreamingChannelList {NS}>\
             <StreamingChannel><id>101</id><channelName>Cam</channelName></StreamingChannel>\
             <StreamingChannel><id>102</id><channelName>Cam</channelName></StreamingChannel>\
             <StreamingChannel><id>201</id><channelName>Cam 2</channelName></StreamingChannel>\
             <StreamingChannel><id>203</id></StreamingChannel>\
             </StreamingChannelList>"
        )),
        _ => Reply::status(404, ""),
    }));
    let r = server.client(PASS).channels().unwrap();
    assert_eq!(r.sources, ["Streaming/channels"]);
    let ids: Vec<_> = r.channels.iter().map(|c| c.id).collect();
    assert_eq!(ids, [1, 2]);
    assert_eq!(r.channels[1].label(), "Cam 2");
}

#[test]
fn channels_stop_on_wrong_password() {
    let server = Server::start(recorder(None, |_| Reply::xml("")));
    assert_eq!(
        server.client("wrong").channels(),
        Err(IsapiError::Unauthorized)
    );
    // Після першої відмови інші ендпоінти не пробуємо.
    assert_eq!(server.requests().len(), 2);
}

// ---- Пошук і завантаження записів (етап 6.2) ----

use hikview_isapi::{RecTime, RecordType};

fn item(n: u32, kind: &str) -> String {
    format!(
        "<searchMatchItem><sourceID>x</sourceID><trackID>101</trackID>\
         <timeSpan><startTime>2026-12-14T0{n}:00:00Z</startTime><endTime>2026-12-14T0{n}:30:00Z</endTime></timeSpan>\
         <mediaSegmentDescriptor><contentType>video</contentType><codecType>H.265</codecType>\
         <playbackURI>rtsp://0.0.0.0/Streaming/tracks/101/?starttime=20261214T0{n}0000Z&amp;endtime=20261214T0{n}3000Z&amp;name=00{n}&amp;size=1</playbackURI></mediaSegmentDescriptor>\
         <metadataMatches><metadataDescriptor>recordType.meta.hikvision.com/{kind}</metadataDescriptor></metadataMatches>\
         </searchMatchItem>"
    )
}

fn page(status: &str, items: &[String]) -> Reply {
    Reply::xml(format!(
        "<CMSearchResult {NS}><searchID>x</searchID><responseStatus>true</responseStatus>\
         <responseStatusStrg>{status}</responseStatusStrg><numOfMatches>{}</numOfMatches>\
         <matchList>{}</matchList></CMSearchResult>",
        items.len(),
        items.concat()
    ))
}

fn device_error() -> Reply {
    Reply::status(
        500,
        format!(
            "<ResponseStatus {NS}><statusCode>3</statusCode><statusString>Device Error</statusString>\
             <subStatusCode>deviceError</subStatusCode></ResponseStatus>"
        ),
    )
}

fn day() -> (RecTime, RecTime) {
    let from = RecTime::parse("2026-12-14").unwrap();
    (from, from.next_day())
}

/// Сервер пошуку: відповідь за номером запиту з автентифікацією (0, 1, ...) і тілом.
fn search_server(reply: impl Fn(usize, &str) -> Reply + Send + Sync + 'static) -> Server {
    let n = Arc::new(Mutex::new(0usize));
    Server::start(move |req| {
        if !valid(req, "n1", None) {
            return Some(unauthorized("n1", None, false));
        }
        let mut n = n.lock().unwrap();
        let r = reply(*n, &req.body);
        *n += 1;
        Some(r)
    })
}

fn authed(server: &Server) -> Vec<Request> {
    server
        .requests()
        .into_iter()
        .filter(|r| r.authorization.is_some())
        .collect()
}

#[test]
fn search_pages_until_ok() {
    let server = search_server(|n, _| match n {
        0 => page("MORE", &[item(1, "timing"), item(2, "motion")]),
        _ => page("OK", &[item(3, "AlarmInput")]),
    });
    let (from, to) = day();
    let r = server.client(PASS).search(1, from, to).unwrap();
    assert_eq!(r.segments.len(), 3);
    assert_eq!(r.pages, 2);
    assert!(r.incomplete.is_none() && !r.without_metadata);
    let s = &r.segments[0];
    assert_eq!(s.track, 101);
    assert_eq!(s.start.to_string(), "2026-12-14T01:00:00");
    assert_eq!(s.duration(), Duration::from_secs(1800));
    assert_eq!(s.kind, RecordType::Continuous);
    assert!(s.playback_uri.contains("&endtime="), "{}", s.playback_uri);
    assert_eq!(r.segments[1].kind, RecordType::Motion);
    assert_eq!(r.segments[2].kind, RecordType::Alarm);

    let reqs = authed(&server);
    assert_eq!(reqs.len(), 2);
    assert!(
        reqs.iter()
            .all(|r| r.method == "POST" && r.path == "/ISAPI/ContentMgmt/search")
    );
    assert!(
        reqs[0]
            .body
            .contains("<searchResultPostion>0</searchResultPostion>")
    );
    assert!(
        reqs[1]
            .body
            .contains("<searchResultPostion>2</searchResultPostion>")
    );
    let id = |b: &str| {
        b.split("<searchID>")
            .nth(1)
            .unwrap()
            .split('<')
            .next()
            .unwrap()
            .to_string()
    };
    assert_eq!(id(&reqs[0].body), id(&reqs[1].body));
    assert!(reqs[0].body.contains("<trackID>101</trackID>"));
}

#[test]
fn search_kind_sends_filter_and_keeps_reported_types() {
    let server = search_server(|_, body| {
        assert!(body.contains("recordType.meta.std-cgi.com/VMD"), "{body}");
        page("OK", &[item(1, "allEvent"), item(2, "AlarmInput")])
    });
    let (from, to) = day();
    let r = server
        .client(PASS)
        .search_kind(1, from, to, Some("VMD"))
        .unwrap();
    // Тип — лише з відповіді, не з фільтра.
    assert_eq!(r.segments[0].kind, RecordType::Unknown);
    assert_eq!(r.segments[1].kind, RecordType::Alarm);
}

#[test]
fn search_keeps_segments_when_a_later_page_fails() {
    let server = search_server(|n, _| match n {
        0 => page("MORE", &[item(1, "timing")]),
        _ => device_error(),
    });
    let (from, to) = day();
    let r = server.client(PASS).search(5, from, to).unwrap();
    assert_eq!(r.segments.len(), 1);
    assert!(matches!(
        r.incomplete,
        Some(IsapiError::Http { status: 500, .. })
    ));
}

#[test]
fn search_device_error_everywhere_means_no_records() {
    let server = search_server(|_, _| device_error());
    let (from, to) = day();
    let r = server.client(PASS).search(5, from, to).unwrap();
    assert!(r.segments.is_empty());
    // По годинах — з metadataList, як і до пошуку.
    assert!(!r.without_metadata);
    assert!(r.incomplete.is_none());
    // Доба з metadataList, без нього, потім 24 години (лише з metadataList).
    assert_eq!(authed(&server).len(), 2 + 24);
    // Жодна година не відповіла: порожній чи вимкнений канал, записів немає.
    assert!(r.unavailable.is_empty());
}

/// Година запиту `hh` з тіла пошуку.
fn hour_of(body: &str) -> u32 {
    let t = body.split("<startTime>").nth(1).unwrap();
    t[11..13].parse().unwrap()
}

#[test]
fn search_by_hours_after_device_error() {
    // Як DS-7216HUHI-K2 V4.25: доба — deviceError, по годинах: 07–09 і 11–20 — deviceError,
    // о 10 — записи, решта — NO MATCHES.
    let server = search_server(|n, body| {
        if n < 2 {
            return device_error();
        }
        match hour_of(body) {
            7 | 8 | 11..=20 => device_error(),
            // Запис через межу 10:00 приходить за обидві години (дублікат відкидається).
            9 | 10 => page("OK", &[item(1, "VMD")]),
            _ => page("NO MATCHES", &[]),
        }
    });
    let (from, to) = day();
    let c = server.client(PASS);
    let r = c.search(1, from, to).unwrap();
    assert_eq!(r.segments.len(), 1);
    let at = |h: &str| RecTime::parse(&format!("2026-12-14T{h}:00:00")).unwrap();
    assert_eq!(
        r.unavailable,
        vec![(at("07"), at("09")), (at("11"), at("21"))]
    );
    assert!(r.incomplete.is_none() && !r.without_metadata);
    let reqs = authed(&server);
    assert_eq!(reqs.len(), 2 + 24);
    assert!(reqs[2..].iter().all(|r| r.body.contains("metadataList")));
    // Порожня відповідь без metadataList не вмикає режим «без metadataList» назавжди.
    let before = reqs.len();
    c.search(1, from, to).unwrap();
    assert!(authed(&server)[before].body.contains("metadataList"));
}

#[test]
fn search_by_hours_stops_on_other_errors() {
    let server = search_server(|n, body| {
        if n < 2 || hour_of(body) < 3 {
            device_error()
        } else {
            Reply::status(401, "")
        }
    });
    let (from, to) = day();
    let r = server.client(PASS).search(1, from, to).unwrap();
    assert!(r.incomplete.is_some());
    assert_eq!(r.unavailable, vec![(from, to)]);
}

#[test]
fn search_error_with_status_200_is_not_empty_archive() {
    let server = search_server(|_, _| {
        Reply::xml(format!(
            "<?xml version=\"1.0\"?>\n<ResponseStatus {NS}><statusCode>5</statusCode>\
             <statusString>Invalid XML Format</statusString><subStatusCode>badXmlContent</subStatusCode></ResponseStatus>"
        ))
    });
    let (from, to) = day();
    assert_eq!(
        server.client(PASS).search(1, from, to),
        Err(IsapiError::Http {
            status: 200,
            message: "badXmlContent (Invalid XML Format)".into()
        })
    );
}

#[test]
fn search_reports_truncation() {
    let server = search_server(|_, _| page("MORE", &[item(1, "timing")]));
    let (from, to) = day();
    let r = server.client(PASS).search(1, from, to).unwrap();
    assert_eq!(r.pages, hikview_isapi::MAX_PAGES);
    assert_eq!(r.incomplete, Some(IsapiError::Truncated(r.segments.len())));
}

#[test]
fn search_remembers_rejected_metadata() {
    let server = search_server(|_, body| {
        if body.contains("metadataList") {
            device_error()
        } else {
            page("OK", &[item(1, "timing")])
        }
    });
    let (from, to) = day();
    let c = server.client(PASS);
    c.search(1, from, to).unwrap();
    let before = authed(&server).len();
    let r = c.search(2, from, to).unwrap();
    // Другий пошук — одразу без metadataList, один запит.
    assert_eq!(authed(&server).len(), before + 1);
    assert_eq!(r.segments.len(), 1);
}

#[test]
fn search_without_metadata_when_firmware_rejects_it() {
    let server = search_server(|_, body| {
        if body.contains("metadataList") {
            device_error()
        } else {
            page("OK", &[item(1, "timing")])
        }
    });
    let (from, to) = day();
    let r = server.client(PASS).search(1, from, to).unwrap();
    assert!(r.without_metadata);
    assert_eq!(r.segments.len(), 1);
}

#[test]
fn search_retries_transient_500() {
    let server = search_server(|n, _| match n {
        0 => Reply::status(500, ""),
        _ => page("NO MATCHES", &[]),
    });
    let (from, to) = day();
    let r = server.client(PASS).search(1, from, to).unwrap();
    assert!(r.segments.is_empty() && !r.without_metadata);
    assert_eq!(authed(&server).len(), 2);
}

#[test]
fn search_rejects_bad_arguments() {
    let server = search_server(|_, _| page("OK", &[]));
    let (from, to) = day();
    let c = server.client(PASS);
    assert!(matches!(c.search(0, from, to), Err(IsapiError::Invalid(_))));
    assert!(matches!(c.search(1, to, from), Err(IsapiError::Invalid(_))));
    assert!(server.requests().is_empty());
}

#[test]
fn download_falls_back_to_post_and_streams() {
    let data = "x".repeat(200_000);
    let n = Arc::new(Mutex::new(0usize));
    let server = Server::start({
        let data = data.clone();
        move |req| {
            if !valid(req, "n1", None) {
                return Some(unauthorized("n1", None, false));
            }
            *n.lock().unwrap() += 1;
            Some(if req.method == "GET" {
                Reply::status(405, "")
            } else {
                Reply {
                    status: 200,
                    headers: vec!["Content-Type: video/mp4".into()],
                    body: data.clone(),
                }
            })
        }
    });
    let mut out = Vec::new();
    let mut calls = 0;
    let d = server
        .client(PASS)
        .download(
            "rtsp://h/t?a=1&b=2",
            &mut out,
            Duration::from_secs(10),
            |_| {
                calls += 1;
                true
            },
        )
        .unwrap();
    assert_eq!(d.bytes, 200_000);
    assert_eq!(d.method, "POST");
    assert!(!d.stopped);
    assert_eq!(out.len(), 200_000);
    assert!(calls >= 1);
    assert_eq!(d.content_type, "video/mp4");
    // playbackURI екрановано в тілі запиту.
    assert!(server.requests().iter().any(|r| {
        r.body
            .contains("<playbackURI>rtsp://h/t?a=1&amp;b=2</playbackURI>")
    }));

    // Помилка XML з кодом 200 замість запису.
    let server2 = search_server(|_, _| {
        Reply::xml(format!(
            "<ResponseStatus {NS}><statusCode>4</statusCode><subStatusCode>invalidOperation</subStatusCode></ResponseStatus>"
        ))
    });
    let mut sink = Vec::new();
    let e = server2
        .client(PASS)
        .download("rtsp://h/t", &mut sink, Duration::from_secs(5), |_| true)
        .unwrap_err();
    assert!(
        matches!(&e, IsapiError::Http { message, .. } if message.contains("invalidOperation")),
        "{e}"
    );
    assert!(sink.is_empty());

    // Зупинка колбеком.
    let mut out = Vec::new();
    let d = server
        .client(PASS)
        .download("rtsp://h/t", &mut out, Duration::from_secs(10), |_| false)
        .unwrap();
    assert!(d.stopped && d.bytes > 0 && d.bytes < 200_000);
}

#[test]
fn download_timeout_while_reading_body() {
    let server = search_server(|_, _| Reply {
        status: 200,
        headers: vec![
            "Content-Type: video/mp4".into(),
            "Content-Length: 100000".into(),
            "X-Test-Hold: 1".into(),
        ],
        body: "x".repeat(1000),
    });
    let mut sink = Vec::new();
    let started = Instant::now();
    let e = server
        .client(PASS)
        .download("rtsp://h/t", &mut sink, Duration::from_millis(800), |_| {
            true
        })
        .unwrap_err();
    assert_eq!(e, IsapiError::Timeout(Duration::from_millis(800)));
    assert!(started.elapsed() < Duration::from_secs(2));
}

/// Потік подій (Фаза 9): Digest, multipart з двома подіями, кінець потоку; зупинка з
/// `on_item`.
#[test]
fn alert_stream_reads_events_after_digest() {
    use hikview_isapi::StreamItem;
    let alert = |kind: &str, state: &str| {
        format!(
            "<EventNotificationAlert {NS}><channelID>2</channelID><dateTime>2026-12-20T14:02:10+02:00</dateTime><eventType>{kind}</eventType><eventState>{state}</eventState></EventNotificationAlert>"
        )
    };
    let body = format!(
        "--boundary\r\nContent-Type: application/xml\r\n\r\n{}\r\n--boundary\r\nContent-Type: application/xml\r\n\r\n{}\r\n--boundary--\r\n",
        alert("VMD", "active"),
        alert("videoloss", "inactive")
    );
    let server = Server::start(move |req| {
        assert_eq!(req.path, "/ISAPI/Event/notification/alertStream");
        if !valid(req, "n1", None) {
            return Some(unauthorized("n1", None, false));
        }
        Some(Reply {
            status: 200,
            headers: vec!["Content-Type: multipart/mixed; boundary=boundary".into()],
            body: body.clone(),
        })
    });
    let client = server.client(PASS);
    let mut alerts = Vec::new();
    client
        .alert_stream(Duration::from_secs(5), |item| {
            if let StreamItem::Alert(a) = item {
                alerts.push((a.channel, a.kind, a.active));
            }
            true
        })
        .unwrap();
    assert_eq!(
        alerts,
        [
            (Some(2), "VMD".to_string(), true),
            (Some(2), "videoloss".to_string(), false)
        ]
    );
    // Зупинка після першої події.
    let mut n = 0;
    client
        .alert_stream(Duration::from_secs(5), |item| {
            n += usize::from(matches!(item, StreamItem::Alert(_)));
            false
        })
        .unwrap();
    assert!(n <= 1);
    // Невірний пароль — одна спроба, помилка входу.
    let err = server
        .client("wrong")
        .alert_stream(Duration::from_secs(5), |_| true)
        .unwrap_err();
    assert!(matches!(err, IsapiError::Unauthorized), "{err:?}");
}
