//! Клієнт Hik-Connect проти локального HTTP-сервера, що відповідає як хмарний API:
//! вхід, регіональний сервер, помилки входу, сторінки списку, кінець сесії, оновлення.
//! Дані синтетичні: серійні номери й адреси вигадані (адреси з документаційних мереж).

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use hikview_hikconnect::{Client, Config, HikConnectError, Session, TargetKind};

const FEATURE: &str = "00112233445566778899aabbccddeeff";
const ACCOUNT: &str = "user+test@example.org";
const PASS: &str = "test-pass";
/// MD5 від `test-pass`.
const PASS_MD5: &str = "380e5dc89564f30713ad54bf06aacea8";

#[derive(Debug, Clone)]
struct Request {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
    body: String,
}

impl Request {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
    fn form(&self, name: &str) -> Option<String> {
        self.body.split('&').find_map(|kv| {
            let (k, v) = kv.split_once('=')?;
            (k == name).then(|| decode(v))
        })
    }
}

fn decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' => {
                out.push(u8::from_str_radix(&s[i + 1..i + 3], 16).unwrap());
                i += 3;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8(out).unwrap()
}

/// Відповідь: код HTTP і тіло; `None` — не відповідати (таймаут).
type Handler = dyn Fn(&Request) -> Option<(u16, String)> + Send + Sync;

struct Server {
    port: u16,
    log: Arc<Mutex<Vec<Request>>>,
}

impl Server {
    fn start(handler: impl Fn(&Request) -> Option<(u16, String)> + Send + Sync + 'static) -> Self {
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

    fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    fn client(&self) -> Client {
        let mut cfg = Config::new(FEATURE);
        cfg.base_url = self.url();
        cfg.timeout = Duration::from_millis(500);
        cfg.trusted_domains = vec!["127.0.0.1".into()];
        cfg.allow_http = true;
        Client::new(cfg).unwrap()
    }

    fn session(&self) -> Session {
        Session {
            base_url: self.url(),
            session_id: "sid-1".into(),
            refresh_id: "rid-1".into(),
            user_id: "u-1".into(),
            expires_at: None,
        }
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
    let mut headers = Vec::new();
    let mut length = 0usize;
    loop {
        let mut h = String::new();
        if reader.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" {
            break;
        }
        let (name, value) = h.split_once(':').unwrap_or((&h, ""));
        let value = value.trim().to_string();
        if name.eq_ignore_ascii_case("content-length") {
            length = value.parse().unwrap_or(0);
        }
        headers.push((name.to_string(), value));
    }
    let mut body = vec![0; length];
    let _ = reader.read_exact(&mut body);
    let request = Request {
        method,
        path,
        headers,
        body: String::from_utf8_lossy(&body).into_owned(),
    };
    log.lock().unwrap().push(request.clone());
    let Some((status, body)) = handler(&request) else {
        thread::sleep(Duration::from_secs(2));
        return;
    };
    if body == STALL {
        // Заголовки є, тіло обривається: таймаут під час читання тіла.
        let mut stream = stream;
        let _ = stream.write_all(
            b"HTTP/1.1 200 X\r\nConnection: close\r\nContent-Length: 1000\r\n\r\n{\"meta\":",
        );
        thread::sleep(Duration::from_secs(2));
        return;
    }
    let out = format!(
        "HTTP/1.1 {status} X\r\nConnection: close\r\nContent-Type: application/json\r\n\
         Content-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let mut stream = stream;
    let _ = stream.write_all(out.as_bytes());
}

/// Тіло-позначка: сервер шле заголовки й початок тіла, далі мовчить.
const STALL: &str = "<stall>";

fn ok_login() -> String {
    r#"{"meta":{"code":200},"loginSession":{"sessionId":"sid-1","rfSessionId":"rid-1",
        "expireTime":1700000000000},"loginUser":{"userId":"u-1"}}"#
        .into()
}

#[test]
fn login_sends_md5_and_headers() {
    let server = Server::start(|_| Some((200, ok_login())));
    let session = server.client().login(ACCOUNT, PASS, None).unwrap();
    assert_eq!(session.session_id, "sid-1");
    assert_eq!(session.refresh_id, "rid-1");
    assert_eq!(session.user_id, "u-1");
    assert_eq!(session.expires_at, Some(1_700_000_000));
    assert_eq!(session.base_url, server.url());

    let r = &server.requests()[0];
    assert_eq!(r.method, "POST");
    assert_eq!(r.path, "/v3/users/login/v2");
    assert_eq!(r.form("account").as_deref(), Some(ACCOUNT));
    assert_eq!(r.form("password").as_deref(), Some(PASS_MD5));
    assert_eq!(r.form("featureCode").as_deref(), Some(FEATURE));
    assert_eq!(r.form("authCode"), None);
    assert!(!r.body.contains(PASS), "пароль відкритим текстом");
    assert_eq!(r.header("clientType"), Some("55"));
    assert_eq!(r.header("featureCode"), Some(FEATURE));
}

#[test]
fn verification_code_is_sent() {
    let server = Server::start(|r| {
        Some(match r.form("authCode") {
            Some(c) if c == "123456" => (200, ok_login()),
            _ => (
                200,
                r#"{"meta":{"code":60020,"message":"need code"}}"#.into(),
            ),
        })
    });
    let c = server.client();
    assert_eq!(
        c.login(ACCOUNT, PASS, None),
        Err(HikConnectError::VerificationRequired)
    );
    assert!(c.login(ACCOUNT, PASS, Some(" 123456 ")).is_ok());
}

#[test]
fn regional_redirect() {
    let regional = Server::start(|_| Some((200, ok_login())));
    let domain = regional.url();
    let global = Server::start(move |_| {
        Some((
            200,
            format!(r#"{{"meta":{{"code":1100}},"loginArea":{{"apiDomain":"{domain}"}}}}"#),
        ))
    });
    let session = global.client().login(ACCOUNT, PASS, None).unwrap();
    assert_eq!(session.base_url, regional.url());
    assert_eq!(global.requests().len(), 1);
    let r = &regional.requests()[0];
    assert_eq!(r.form("password").as_deref(), Some(PASS_MD5));
}

#[test]
fn untrusted_redirect_does_not_send_password_there() {
    let global = Server::start(|_| {
        Some((
            200,
            r#"{"meta":{"code":1100},"loginArea":{"apiDomain":"api.evil.example"}}"#.into(),
        ))
    });
    assert_eq!(
        global.client().login(ACCOUNT, PASS, None),
        Err(HikConnectError::UntrustedDomain("api.evil.example".into()))
    );
    assert_eq!(global.requests().len(), 1);
}

#[test]
fn redirect_loop_stops() {
    let server = Server::start(|_| None);
    let domain = server.url();
    let looping = Server::start(move |_| {
        Some((
            200,
            format!(r#"{{"meta":{{"code":1100}},"loginArea":{{"apiDomain":"{domain}"}}}}"#),
        ))
    });
    // Перший сервер направляє на другий, а той не відповідає: таймаут, а не зациклення.
    assert!(matches!(
        looping.client().login(ACCOUNT, PASS, None),
        Err(HikConnectError::Timeout(_))
    ));
    let self_loop = Server::start(|r| {
        let host = r.header("host").unwrap_or_default().to_string();
        Some((
            200,
            format!(r#"{{"meta":{{"code":1100}},"loginArea":{{"apiDomain":"http://{host}"}}}}"#),
        ))
    });
    assert!(matches!(
        self_loop.client().login(ACCOUNT, PASS, None),
        Err(HikConnectError::Api { code: 1100, .. })
    ));
    assert_eq!(self_loop.requests().len(), 3);
}

#[test]
fn login_errors() {
    for (code, expected) in [
        (1013, HikConnectError::WrongCredentials),
        (1015, HikConnectError::CaptchaRequired),
        (6002, HikConnectError::TerminalBinding),
    ] {
        let server =
            Server::start(move |_| Some((200, format!(r#"{{"meta":{{"code":{code}}}}}"#))));
        assert_eq!(server.client().login(ACCOUNT, PASS, None), Err(expected));
    }
    let server = Server::start(|_| Some((500, "<html>oops</html>".into())));
    assert_eq!(
        server.client().login(ACCOUNT, PASS, None),
        Err(HikConnectError::Http(500))
    );
    let server = Server::start(|_| Some((200, "not json".into())));
    assert!(matches!(
        server.client().login(ACCOUNT, PASS, None),
        Err(HikConnectError::Json(_))
    ));
    assert!(matches!(
        server.client().login(" ", PASS, None),
        Err(HikConnectError::Invalid(_))
    ));
    assert!(
        server.requests().len() == 1,
        "порожній логін не надсилається"
    );
}

#[test]
fn device_pages_and_addresses() {
    let server = Server::start(|r| {
        let page2 = r.path.contains("offset=2");
        Some((
            200,
            if page2 {
                r#"{"meta":{"code":200},"page":{"hasNext":false},
                   "deviceInfos":[{"deviceSerial":"SN-C","name":"C"}],
                   "statusInfos":{"SN-C":{"globalStatus":0}}}"#
                    .into()
            } else {
                r#"{"meta":{"code":200},"page":{"hasNext":true},
                   "deviceInfos":[{"deviceSerial":"SN-A","name":"A","deviceType":"NVR"},
                                  {"deviceSerial":"SN-B","name":"B"}],
                   "connectionInfos":{"SN-A":{"localIp":"10.0.0.2","netIp":"203.0.113.4",
                                              "netRtspPort":10554}},
                   "statusInfos":{"SN-A":{"globalStatus":1}}}"#
                    .into()
            },
        ))
    });
    let devices = server.client().devices(&server.session()).unwrap();
    assert_eq!(
        devices.iter().map(|d| d.name.as_str()).collect::<Vec<_>>(),
        ["A", "B", "C"]
    );
    assert_eq!(devices[0].online, Some(true));
    assert_eq!(devices[2].online, Some(false));
    let t = devices[0].targets();
    assert_eq!(t[0].kind, TargetKind::Net);
    assert_eq!((t[0].host.as_str(), t[0].rtsp_port), ("203.0.113.4", 10554));

    let reqs = server.requests();
    assert_eq!(reqs.len(), 2);
    assert!(
        reqs[0]
            .path
            .starts_with("/v3/userdevices/v1/devices/pagelist?")
    );
    assert!(reqs[0].path.contains("offset=0"));
    assert!(reqs[1].path.contains("offset=2"));
    assert_eq!(reqs[0].header("sessionId"), Some("sid-1"));
    assert_eq!(reqs[0].header("userId"), Some("u-1"));
}

#[test]
fn older_list_path_on_404() {
    let server = Server::start(|r| {
        Some(if r.path.contains("/resources/") {
            (
                200,
                r#"{"meta":{"code":200},"deviceInfos":[{"deviceSerial":"SN-A"}]}"#.into(),
            )
        } else {
            (404, String::new())
        })
    });
    assert_eq!(server.client().devices(&server.session()).unwrap().len(), 1);
    let server = Server::start(|_| Some((404, String::new())));
    assert_eq!(
        server.client().devices(&server.session()),
        Err(HikConnectError::Http(404))
    );
    assert_eq!(server.requests().len(), 2);
}

#[test]
fn expired_session() {
    for (status, body) in [
        (401, String::new()),
        (200, r#"{"meta":{"code":10002}}"#.to_string()),
    ] {
        let server = Server::start(move |_| Some((status, body.clone())));
        assert_eq!(
            server.client().devices(&server.session()),
            Err(HikConnectError::SessionExpired)
        );
    }
}

#[test]
fn refresh_session() {
    let server = Server::start(|r| {
        Some(if r.form("refreshSessionId").as_deref() == Some("rid-1") {
            (
                200,
                r#"{"meta":{"code":200},"sessionInfo":{"sessionId":"sid-2",
                    "refreshSessionId":"rid-2"}}"#
                    .into(),
            )
        } else {
            (200, r#"{"meta":{"code":1001}}"#.into())
        })
    });
    let c = server.client();
    let mut s = server.session();
    c.refresh(&mut s).unwrap();
    assert_eq!(
        (s.session_id.as_str(), s.refresh_id.as_str()),
        ("sid-2", "rid-2")
    );
    let r = &server.requests()[0];
    assert_eq!(
        (r.method.as_str(), r.path.as_str()),
        ("PUT", "/v3/apigateway/login")
    );
    // Старий refresh_id уже не дійсний.
    assert_eq!(c.refresh(&mut s), Err(HikConnectError::SessionExpired));
}

#[test]
fn timeout() {
    let server = Server::start(|_| None);
    assert_eq!(
        server.client().login(ACCOUNT, PASS, None),
        Err(HikConnectError::Timeout(Duration::from_millis(500)))
    );
}

#[test]
fn timeout_while_reading_body() {
    let server = Server::start(|_| Some((200, STALL.into())));
    assert_eq!(
        server.client().login(ACCOUNT, PASS, None),
        Err(HikConnectError::Timeout(Duration::from_millis(500)))
    );
}

#[test]
fn server_ignoring_offset_does_not_repeat_devices() {
    let server = Server::start(|_| {
        Some((
            200,
            r#"{"meta":{"code":200},"page":{"hasNext":true},
               "deviceInfos":[{"deviceSerial":"SN-A"},{"deviceSerial":"SN-B"}]}"#
                .into(),
        ))
    });
    let devices = server.client().devices(&server.session()).unwrap();
    assert_eq!(devices.len(), 2);
    // Друга сторінка нічого нового не дала: третьої не запитуємо.
    assert_eq!(server.requests().len(), 2);
}

#[test]
fn too_many_pages_is_an_error() {
    let n = std::sync::atomic::AtomicUsize::new(0);
    let server = Server::start(move |_| {
        let i = n.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Some((
            200,
            format!(
                r#"{{"meta":{{"code":200}},"page":{{"hasNext":true}},
                   "deviceInfos":[{{"deviceSerial":"SN-{i}"}}]}}"#
            ),
        ))
    });
    assert!(matches!(
        server.client().devices(&server.session()),
        Err(HikConnectError::Api { .. })
    ));
    assert_eq!(server.requests().len(), hikview_hikconnect::MAX_PAGES);
}

#[test]
fn redirect_with_url_tricks_is_refused() {
    // Довірений домен у тестах — 127.0.0.1; «чужий» сервер слухає на іншому порту.
    let attacker = Server::start(|_| Some((200, ok_login())));
    for sep in ["#", "?", "\\", "/", "@"] {
        let domain = format!("http://127.0.0.1:{}{sep}.127.0.0.1", attacker.port);
        let reply = format!(
            r#"{{"meta":{{"code":1100}},"loginArea":{{"apiDomain":{}}}}}"#,
            serde_json_string(&domain)
        );
        let global = Server::start(move |_| Some((200, reply.clone())));
        assert!(
            matches!(
                global.client().login(ACCOUNT, PASS, None),
                Err(HikConnectError::UntrustedDomain(_))
            ),
            "{sep}"
        );
    }
    assert!(
        attacker.requests().is_empty(),
        "пароль пішов на чужий сервер"
    );
}

fn serde_json_string(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}
