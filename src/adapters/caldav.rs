//! CalDAV: WebDAV sync, with comparison of ctag and etags where a server lacks it.
use super::*;
use reqwest::Method;
use std::collections::BTreeMap;
use std::fmt::Write;
use std::sync::Mutex;

pub struct CalDav {
    http: Arc<Http>,
    base: url::Url,
    user: String,
    pass: String,
    addrs: Vec<String>,
    digest: Mutex<Option<digest_auth::WwwAuthenticateHeader>>,
}

struct Item {
    href: String,
    status: u16,
    etag: String,
    data: String,
}

fn local<'a>(n: roxmltree::Node<'a, 'a>, name: &str) -> Option<roxmltree::Node<'a, 'a>> {
    n.descendants().find(|d| d.tag_name().name() == name)
}

fn parse_multistatus(x: &str) -> ARes<(Vec<Item>, Option<String>)> {
    let bad = || AErr::Other("the calendar server sent an unreadable answer".into());
    let doc = roxmltree::Document::parse(x).map_err(|_| bad())?;
    let mut out = vec![];
    for r in doc.descendants().filter(|n| n.tag_name().name() == "response") {
        let txt = |name: &str| local(r, name).and_then(|n| n.text()).unwrap_or("").trim().to_string();
        let status = r
            .children()
            .find(|n| n.tag_name().name() == "status")
            .and_then(|n| n.text())
            .and_then(|t| t.split_whitespace().nth(1))
            .and_then(|c| c.parse().ok())
            .unwrap_or(200);
        out.push(Item { href: txt("href"), status, etag: txt("getetag"), data: local(r, "calendar-data").and_then(|n| n.text()).unwrap_or("").to_string() });
    }
    let token = doc.root_element().children().find(|n| n.tag_name().name() == "sync-token").and_then(|n| n.text()).map(|t| t.trim().to_string());
    Ok((out, token))
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

impl CalDav {
    pub fn new(http: Arc<Http>, url: &str, user: String, pass: String, addrs: Vec<String>) -> ARes<Self> {
        let mut base = http.check(url)?;
        if !base.path().ends_with('/') {
            let p = format!("{}/", base.path());
            base.set_path(&p);
        }
        Ok(CalDav { http, base, user, pass, addrs, digest: Mutex::new(None) })
    }

    async fn req(&self, method: &str, href: &str, headers: &[(&str, &str)], body: &str) -> ARes<Response> {
        let url = self.base.join(href).map_err(|_| AErr::Other("the calendar server sent a bad address".into()))?;
        if url.origin() != self.base.origin() {
            return Err(AErr::Other("the calendar server pointed to another host".into()));
        }
        for attempt in 0..2 {
            let mut r = self.http.client.request(Method::from_bytes(method.as_bytes()).unwrap(), url.clone());
            let auth = self.digest.lock().unwrap().as_mut().map(|d| {
                let path = url[url::Position::BeforePath..url::Position::AfterQuery].to_string();
                let ctx = digest_auth::AuthContext::new_with_method(
                    self.user.clone(),
                    self.pass.clone(),
                    path,
                    None::<&[u8]>,
                    digest_auth::HttpMethod::from(method.to_string()),
                );
                d.respond(&ctx).map(|a| a.to_header_string())
            });
            r = match auth {
                Some(Ok(a)) => r.header("Authorization", a),
                _ => r.basic_auth(&self.user, Some(&self.pass)),
            };
            for (k, v) in headers {
                r = r.header(*k, *v);
            }
            let resp = r.body(body.to_string()).send().await?;
            let s = resp.status().as_u16();
            if s == 401 && attempt == 0 {
                let offer = resp
                    .headers()
                    .get_all("www-authenticate")
                    .iter()
                    .filter_map(|h| h.to_str().ok())
                    .find(|h| h.get(..6).is_some_and(|p| p.eq_ignore_ascii_case("digest")))
                    .and_then(|h| digest_auth::parse(h).ok());
                if offer.is_some() {
                    *self.digest.lock().unwrap() = offer;
                    continue;
                }
            }
            return match s {
                401 => Err(AErr::Auth("the calendar server rejected the username or password".into())),
                429 => Err(AErr::RateLimited(retry_after(&resp))),
                503 if resp.headers().contains_key("retry-after") => Err(AErr::RateLimited(retry_after(&resp))),
                _ => Ok(resp),
            };
        }
        Err(AErr::Auth("the calendar server rejected the username or password".into()))
    }

    async fn xml(&self, method: &str, href: &str, depth: &str, body: &str) -> ARes<(u16, String)> {
        let r = self.req(method, href, &[("Depth", depth), ("Content-Type", "application/xml; charset=utf-8")], body).await?;
        Ok((r.status().as_u16(), r.text().await?))
    }

    fn remote(&self, id: String, version: String, data: &str) -> Option<Remote> {
        let cal = Cal::parse(data).ok()?;
        let m = cal.main()?;
        let declined = self.addrs.iter().any(|a| m.partstat(a).as_deref() == Some("declined"));
        let marker = m.get("X-CALMIRROR-LINK").map(|l| Marker { kind: m.text("X-CALMIRROR-ORIGIN").into(), link: l.into() });
        Some(Remote { id, version, marker, declined, skip: false, invited: None, cal })
    }

    async fn fetch(&self, hrefs: &[String]) -> ARes<Vec<Change>> {
        let mut out = vec![];
        for chunk in hrefs.chunks(100) {
            let mut b = String::from(
                r#"<?xml version="1.0"?><c:calendar-multiget xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav"><d:prop><d:getetag/><c:calendar-data/></d:prop>"#,
            );
            for h in chunk {
                let _ = write!(b, "<d:href>{}</d:href>", esc(h));
            }
            b.push_str("</c:calendar-multiget>");
            let (s, x) = self.xml("REPORT", self.base.path(), "1", &b).await?;
            if s != 207 {
                return Err(AErr::Other(format!("the calendar server answered {s}")));
            }
            for i in parse_multistatus(&x)?.0 {
                if i.status == 404 {
                    out.push(Change::Removed(i.href));
                } else if let Some(r) = self.remote(i.href, i.etag, &i.data) {
                    out.push(Change::Upsert(Box::new(r)));
                }
            }
        }
        Ok(out)
    }

    /// `None` when the server does not offer the sync report.
    async fn sync(&self, token: Option<&str>) -> ARes<Option<Changes>> {
        let (mut changed, mut gone, mut tok) = (vec![], vec![], token.unwrap_or("").to_string());
        loop {
            let b = format!(
                r#"<?xml version="1.0"?><d:sync-collection xmlns:d="DAV:"><d:sync-token>{}</d:sync-token><d:sync-level>1</d:sync-level><d:prop><d:getetag/></d:prop></d:sync-collection>"#,
                esc(&tok)
            );
            let (s, x) = self.xml("REPORT", self.base.path(), "0", &b).await?;
            if s != 207 {
                return match s {
                    404 => Err(AErr::Other("the calendar was not found on the server".into())),
                    _ if s >= 500 => Err(AErr::Other(format!("the calendar server answered {s}"))),
                    _ if token.is_some() => Err(AErr::MarkerGone),
                    _ => Ok(None),
                };
            }
            let (items, next) = parse_multistatus(&x)?;
            let more = items.iter().any(|i| i.status == 507);
            for i in items {
                match i.status {
                    404 => gone.push(i.href),
                    507 => {}
                    _ if i.href.ends_with('/') => {}
                    _ => changed.push(i.href),
                }
            }
            let Some(next) = next else { return Ok(None) };
            let stuck = next == tok;
            tok = next;
            if !more || stuck {
                break;
            }
        }
        let mut items = self.fetch(&changed).await?;
        items.extend(gone.into_iter().map(Change::Removed));
        Ok(Some(Changes { items, marker: format!("sync:{tok}"), full_since: token.is_none().then_some(0) }))
    }

    async fn ctag(&self) -> ARes<String> {
        let (s, x) = self
            .xml(
                "PROPFIND",
                self.base.path(),
                "0",
                r#"<?xml version="1.0"?><d:propfind xmlns:d="DAV:" xmlns:s="http://calendarserver.org/ns/"><d:prop><s:getctag/></d:prop></d:propfind>"#,
            )
            .await?;
        if s != 207 {
            return Err(AErr::Other(format!("the calendar server answered {s}")));
        }
        let d = roxmltree::Document::parse(&x).map_err(|_| AErr::Other("the calendar server sent an unreadable answer".into()))?;
        let tag = d.descendants().find(|n| n.tag_name().name() == "getctag").and_then(|n| n.text()).unwrap_or("").to_string();
        Ok(tag)
    }

    async fn compare(&self, old: Option<&str>) -> ARes<Changes> {
        let (old_tag, old_etags): (String, BTreeMap<String, String>) = old.and_then(|o| serde_json::from_str(o).ok()).unwrap_or_default();
        let tag = self.ctag().await?;
        if let Some(old) = old.filter(|_| !tag.is_empty() && tag == old_tag) {
            return Ok(Changes { items: vec![], marker: format!("etag:{old}"), full_since: None });
        }
        let (s, x) = self
            .xml("PROPFIND", self.base.path(), "1", r#"<?xml version="1.0"?><d:propfind xmlns:d="DAV:"><d:prop><d:getetag/></d:prop></d:propfind>"#)
            .await?;
        if s != 207 {
            return Err(AErr::Other(format!("the calendar server answered {s}")));
        }
        let now: BTreeMap<String, String> = parse_multistatus(&x)?.0.into_iter().filter(|i| !i.href.ends_with('/')).map(|i| (i.href, i.etag)).collect();
        let changed: Vec<String> = now.iter().filter(|(h, e)| old_etags.get(*h) != Some(e)).map(|(h, _)| h.clone()).collect();
        let mut items = self.fetch(&changed).await?;
        items.extend(old_etags.keys().filter(|h| !now.contains_key(*h)).map(|h| Change::Removed(h.clone())));
        Ok(Changes { items, marker: format!("etag:{}", serde_json::to_string(&(tag, now)).unwrap_or_default()), full_since: old.is_none().then_some(0) })
    }
}

#[async_trait]
impl Adapter for CalDav {
    async fn changes_since(&self, marker: Option<&str>) -> ARes<Changes> {
        if let Some(old) = marker.and_then(|m| m.strip_prefix("etag:")) {
            return self.compare(Some(old)).await;
        }
        match self.sync(marker.and_then(|m| m.strip_prefix("sync:"))).await? {
            Some(c) => Ok(c),
            None => self.compare(None).await,
        }
    }

    async fn get(&self, id: &str) -> ARes<Option<Remote>> {
        let r = self.req("GET", id, &[], "").await?;
        match r.status().as_u16() {
            200 => {
                let tag = r.headers().get("etag").and_then(|h| h.to_str().ok()).unwrap_or("").to_string();
                Ok(self.remote(id.into(), tag, &r.text().await?))
            }
            404 | 410 => Ok(None),
            s => Err(AErr::Other(format!("the calendar server answered {s}"))),
        }
    }

    fn new_id(&self, link: &str) -> String {
        format!("{}cm-{link}.ics", self.base.path())
    }

    async fn put(&self, id: &str, cal: &Cal, _marker: &Marker, if_version: Option<&str>) -> ARes<(String, String)> {
        let mut h = vec![("Content-Type", "text/calendar; charset=utf-8")];
        if let Some(v) = if_version.filter(|v| !v.is_empty()) {
            h.push(("If-Match", v));
        }
        let r = self.req("PUT", id, &h, &cal.to_ics()).await?;
        match r.status().as_u16() {
            200..=204 => {}
            412 => return Err(AErr::Conflict),
            404 | 410 => return Err(AErr::NotFound),
            s => return Err(AErr::Other(format!("the calendar server refused an event ({s})"))),
        }
        // A server that alters what it stores omits the etag; ask for it.
        let tag = match r.headers().get("etag").and_then(|h| h.to_str().ok()) {
            Some(t) => t.to_string(),
            None => self.get(id).await?.map(|r| r.version).unwrap_or_default(),
        };
        Ok((id.into(), tag))
    }

    async fn delete(&self, id: &str) -> ARes<()> {
        match self.req("DELETE", id, &[], "").await?.status().as_u16() {
            200..=204 | 404 | 410 => Ok(()),
            s => Err(AErr::Other(format!("the calendar server refused a deletion ({s})"))),
        }
    }

    async fn test(&self) -> ARes<String> {
        let (s, x) = self
            .xml(
                "PROPFIND",
                self.base.path(),
                "0",
                r#"<?xml version="1.0"?><d:propfind xmlns:d="DAV:"><d:prop><d:displayname/><d:resourcetype/></d:prop></d:propfind>"#,
            )
            .await?;
        if s != 207 {
            return Err(if s == 404 {
                AErr::Other("the calendar was not found on the server".into())
            } else {
                AErr::Other(format!("the calendar server answered {s}"))
            });
        }
        let d = roxmltree::Document::parse(&x).map_err(|_| AErr::Other("the calendar server sent an unreadable answer".into()))?;
        if !d.descendants().any(|n| n.tag_name().name() == "calendar") {
            return Err(AErr::Other("the address is not a calendar; use the address of one calendar, not of the account".into()));
        }
        let name = d.descendants().find(|n| n.tag_name().name() == "displayname").and_then(|n| n.text()).unwrap_or("Calendar").to_string();
        Ok(name)
    }
}
