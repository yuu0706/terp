// 受け口（work-inbox）の項目の一覧を読む。書き込みはしない。
// /api/events は読まない。読むと work-inbox は画面が聞いているとみなし、自身の通知を止めるため。
use super::Item;
use serde_json::Value;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::Path;
use std::time::Duration;

const SERVER_FILE: &str = "server.json";
const TOKEN_HEADER: &str = "X-Work-Inbox-Token";

pub struct Server {
    pub port: u16,
    pub token: String,
}

/// 常駐が書いた接続先を読む。無い・壊れている・書いたプロセスが生きていないときは None。
pub fn read_server(state_dir: &Path) -> Option<Server> {
    let data: Value = serde_json::from_str(&std::fs::read_to_string(state_dir.join(SERVER_FILE)).ok()?).ok()?;
    let port = u16::try_from(data.get("port")?.as_u64()?).ok()?;
    let pid = i32::try_from(data.get("pid")?.as_i64()?).ok()?;
    if pid <= 0 || unsafe { libc::kill(pid, 0) } != 0 {
        return None;
    }
    Some(Server { port, token: data.get("token").and_then(Value::as_str).unwrap_or("").to_string() })
}

pub fn fetch_items(state_dir: &Path, timeout: Duration) -> Result<Vec<Item>, String> {
    let server = read_server(state_dir).ok_or("受け口（work-inbox）に接続できません。常駐が止まっています")?;
    let (status, body) =
        http_get(server.port, "/api/items?include_fixed=1", &[(TOKEN_HEADER, &server.token)], timeout).map_err(|e| format!("受け口から読めません: {e}"))?;
    if status != 200 {
        return Err(format!("受け口が {status} を返しました"));
    }
    match serde_json::from_slice::<Value>(&body) {
        Ok(Value::Array(rows)) => Ok(rows.into_iter().filter_map(|r| r.as_object().cloned()).collect()),
        Ok(_) => Err("受け口の応答の形が違います".into()),
        Err(_) => Err("受け口から読めません: JSON でない応答".into()),
    }
}

/// 手元（127.0.0.1）の HTTP を読む。相手は手元の固定の形の常駐のみなので、汎用の HTTP の部品は使わない。
/// HTTP/1.0 で頼み、相手が接続を閉じるまでを本文として読む。
pub fn http_get(port: u16, path: &str, headers: &[(&str, &str)], timeout: Duration) -> Result<(u16, Vec<u8>), String> {
    let kind = |e: std::io::Error| e.kind().to_string();
    let mut stream = TcpStream::connect_timeout(&SocketAddr::from(([127, 0, 0, 1], port)), timeout).map_err(kind)?;
    stream.set_read_timeout(Some(timeout)).map_err(kind)?;
    stream.set_write_timeout(Some(timeout)).map_err(kind)?;
    let mut request = format!("GET {path} HTTP/1.0\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n");
    for (name, value) in headers {
        if value.contains(['\r', '\n']) {
            return Err("ヘッダーの値に改行があります".into());
        }
        request.push_str(&format!("{name}: {value}\r\n"));
    }
    request.push_str("\r\n");
    stream.write_all(request.as_bytes()).map_err(kind)?;
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).map_err(kind)?;
    let split = raw.windows(4).position(|w| w == b"\r\n\r\n").ok_or("応答にヘッダーの終わりがありません")?;
    let head = String::from_utf8_lossy(&raw[..split]);
    let status = head.split_whitespace().nth(1).and_then(|s| s.parse().ok()).ok_or("応答の状態を読めません")?;
    Ok((status, raw[split + 4..].to_vec()))
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};

    pub fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("jarvis-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// 受け口の代わり。合言葉が合えば body を返し、合わなければ 403 を返す。body は試験の途中で差し替えられる。
    pub fn fake_inbox(dir: &Path, body: Arc<Mutex<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::fs::write(dir.join(SERVER_FILE), format!(r#"{{"port": {port}, "pid": {}, "token": "test-token"}}"#, std::process::id())).unwrap();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).unwrap_or(0);
                let request = String::from_utf8_lossy(&buf[..n]).to_string();
                let ok = request.starts_with("GET /api/items?include_fixed=1 ") && request.contains("X-Work-Inbox-Token: test-token\r\n");
                let (status, text) = if ok { ("200 OK", body.lock().unwrap().clone()) } else { ("403 Forbidden", "{}".to_string()) };
                let _ = stream.write_all(format!("HTTP/1.0 {status}\r\nContent-Type: application/json\r\n\r\n{text}").as_bytes());
            }
        });
    }

    #[test]
    fn items_are_read_with_the_token() {
        let dir = temp_dir("inbox-ok");
        fake_inbox(&dir, Arc::new(Mutex::new(r#"[{"id": "a", "source": "slack"}, "形の違う行"]"#.into())));
        let items = fetch_items(&dir, Duration::from_secs(5)).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["id"], "a");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn stopped_or_refusing_inbox_is_an_error() {
        let dir = temp_dir("inbox-ng");
        assert!(fetch_items(&dir, Duration::from_secs(1)).unwrap_err().contains("常駐が止まっています"));
        // 生きていない pid（常駐が落ちた後に残った server.json）
        std::fs::write(dir.join(SERVER_FILE), r#"{"port": 1, "pid": 2147483646, "token": "x"}"#).unwrap();
        assert!(fetch_items(&dir, Duration::from_secs(1)).is_err());
        fake_inbox(&dir, Arc::new(Mutex::new("[]".into())));
        let text = std::fs::read_to_string(dir.join(SERVER_FILE)).unwrap().replace("test-token", "wrong");
        std::fs::write(dir.join(SERVER_FILE), text).unwrap();
        assert_eq!(fetch_items(&dir, Duration::from_secs(5)).unwrap_err(), "受け口が 403 を返しました");
        let _ = std::fs::remove_dir_all(dir);
    }
}
