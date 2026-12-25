//! An SMTP server that keeps what it is given.
use base64::Engine;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

#[derive(Clone, Debug)]
pub struct Got {
    pub user: String,
    pub from: String,
    pub to: String,
    pub raw: String,
}

pub struct Smtp {
    pub addr: String,
    pub got: Arc<Mutex<Vec<Got>>>,
    pub down: Arc<AtomicBool>,
}

impl Smtp {
    pub async fn start() -> Smtp {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap().to_string();
        let got: Arc<Mutex<Vec<Got>>> = Default::default();
        let down: Arc<AtomicBool> = Default::default();
        let (g, d) = (got.clone(), down.clone());
        tokio::spawn(async move {
            while let Ok((s, _)) = l.accept().await {
                if !d.load(Ordering::SeqCst) {
                    tokio::spawn(talk(s, g.clone()));
                }
            }
        });
        Smtp { addr, got, down }
    }
    pub fn all(&self) -> Vec<Got> {
        self.got.lock().unwrap().clone()
    }
    pub fn count(&self) -> usize {
        self.got.lock().unwrap().len()
    }
    pub fn clear(&self) {
        self.got.lock().unwrap().clear();
    }
}

async fn talk(s: tokio::net::TcpStream, got: Arc<Mutex<Vec<Got>>>) -> std::io::Result<()> {
    let (r, mut w) = s.into_split();
    let mut r = BufReader::new(r);
    let mut m = Got { user: String::new(), from: String::new(), to: String::new(), raw: String::new() };
    w.write_all(b"220 test\r\n").await?;
    let mut line = String::new();
    loop {
        line.clear();
        if r.read_line(&mut line).await? == 0 {
            return Ok(());
        }
        let up = line.to_uppercase();
        let addr = || line.split('<').nth(1).and_then(|x| x.split('>').next()).unwrap_or("").to_string();
        let answer: &[u8] = if up.starts_with("EHLO") {
            b"250-test\r\n250 AUTH PLAIN\r\n"
        } else if up.starts_with("AUTH PLAIN") {
            let b = base64::prelude::BASE64_STANDARD.decode(line[10..].trim()).unwrap();
            m.user = String::from_utf8(b).unwrap().split('\0').nth(1).unwrap().into();
            b"235 ok\r\n"
        } else if up.starts_with("MAIL") {
            m.from = addr();
            b"250 ok\r\n"
        } else if up.starts_with("RCPT") {
            m.to = addr();
            b"250 ok\r\n"
        } else if up.starts_with("DATA") {
            w.write_all(b"354 go\r\n").await?;
            m.raw.clear();
            loop {
                line.clear();
                r.read_line(&mut line).await?;
                if line == ".\r\n" {
                    break;
                }
                m.raw.push_str(line.strip_prefix('.').unwrap_or(&line));
            }
            got.lock().unwrap().push(m.clone());
            b"250 kept\r\n"
        } else if up.starts_with("QUIT") {
            w.write_all(b"221 bye\r\n").await?;
            return Ok(());
        } else {
            b"250 ok\r\n"
        };
        w.write_all(answer).await?;
    }
}

impl Got {
    pub fn header(&self, name: &str) -> String {
        let head = self.raw.split("\r\n\r\n").next().unwrap().replace("\r\n ", " ");
        head.lines().find_map(|l| l.strip_prefix(&format!("{name}: "))).unwrap_or("").to_string()
    }
    /// The decoded calendar part.
    pub fn ics(&self) -> String {
        let at = self.raw.find("text/calendar").expect("there is a calendar part");
        let line = self.raw[..at].rfind("\r\n--").unwrap();
        let part = &self.raw[line + 2..];
        let edge = part.lines().next().unwrap();
        let (head, body) = part.split_once("\r\n\r\n").unwrap();
        let body = body.split(edge).next().unwrap();
        if head.contains("base64") {
            String::from_utf8(base64::prelude::BASE64_STANDARD.decode(body.split_whitespace().collect::<String>()).unwrap()).unwrap()
        } else if head.contains("quoted-printable") {
            let b = body.replace("=\r\n", "");
            let mut out = vec![];
            let mut it = b.bytes();
            while let Some(c) = it.next() {
                if c == b'=' {
                    let h = [it.next().unwrap(), it.next().unwrap()];
                    out.push(u8::from_str_radix(std::str::from_utf8(&h).unwrap(), 16).unwrap());
                } else {
                    out.push(c);
                }
            }
            String::from_utf8(out).unwrap()
        } else {
            body.into()
        }
    }
}
