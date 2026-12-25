//! Published calendar links: conditional GET of one iCalendar file. Read only.
use super::*;
use std::collections::BTreeMap;

pub struct Feed {
    http: Arc<Http>,
    url: url::Url,
    addrs: Vec<String>,
}

const MAX: usize = 20 << 20;

impl Feed {
    pub fn new(http: Arc<Http>, link: &str, addrs: Vec<String>) -> ARes<Self> {
        let link = link.trim();
        let link = link.strip_prefix("webcal://").map_or(link.to_string(), |r| format!("https://{r}"));
        Ok(Feed { url: http.check(&link)?, http, addrs })
    }

    async fn load(&self, etag: &str, modified: &str) -> ARes<Option<(Cal, String)>> {
        let mut q = self.http.client.get(self.url.clone());
        if !etag.is_empty() {
            q = q.header("If-None-Match", etag);
        } else if !modified.is_empty() {
            q = q.header("If-Modified-Since", modified);
        }
        let mut r = q.send().await?;
        match r.status().as_u16() {
            304 => return Ok(None),
            200 => {}
            429 | 503 => return Err(AErr::RateLimited(retry_after(&r))),
            401 | 403 | 404 | 410 => return Err(AErr::Auth("the feed link no longer works".into())),
            s => return Err(AErr::Other(format!("the feed answered {s}"))),
        }
        let h = |k: &str| r.headers().get(k).and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
        let marker = serde_json::to_string(&(h("etag"), h("last-modified"))).unwrap_or_default();
        let mut body = vec![];
        while let Some(c) = r.chunk().await? {
            body.extend_from_slice(&c);
            if body.len() > MAX {
                return Err(AErr::Other("the feed is larger than 20 MB".into()));
            }
        }
        let cal = Cal::parse(&String::from_utf8_lossy(&body)).map_err(|e| AErr::Other(format!("the feed is {e}")))?;
        Ok(Some((cal.normalize(), marker)))
    }
}

#[async_trait]
impl Adapter for Feed {
    async fn changes_since(&self, marker: Option<&str>) -> ARes<Changes> {
        let (etag, modified): (String, String) = marker.and_then(|m| serde_json::from_str(m).ok()).unwrap_or_default();
        let Some((cal, marker)) = self.load(&etag, &modified).await? else {
            return Ok(Changes { items: vec![], marker: marker.unwrap_or("").into(), full_since: None });
        };
        let mut groups: BTreeMap<String, Cal> = BTreeMap::new();
        for e in cal.events() {
            groups.entry(e.text("UID").to_string()).or_default().0.comps.push(e.clone());
        }
        let items = groups
            .into_iter()
            .filter(|(u, _)| !u.is_empty())
            .map(|(uid, cal)| {
                let declined = self.addrs.iter().any(|a| cal.main().and_then(|m| m.partstat(a)).as_deref() == Some("declined"));
                Change::Upsert(Box::new(Remote {
                    id: uid,
                    version: format!("{}{}{}", cal.full_fp(), declined, crate::call::details_fp(&cal)),
                    marker: None,
                    declined,
                    skip: false,
                    invited: None,
                    cal,
                }))
            })
            .collect();
        // Feeds drop past events; only a future event that disappears was cancelled.
        Ok(Changes { items, marker, full_since: Some(crate::db::now()) })
    }
    async fn get(&self, _: &str) -> ARes<Option<Remote>> {
        Err(AErr::Other("a feed cannot be read by event".into()))
    }
    fn new_id(&self, link: &str) -> String {
        link.into()
    }
    async fn put(&self, _: &str, _: &Cal, _: &Marker, _: Option<&str>) -> ARes<(String, String)> {
        Err(AErr::Other("a feed link is read only".into()))
    }
    async fn delete(&self, _: &str) -> ARes<()> {
        Err(AErr::Other("a feed link is read only".into()))
    }
    async fn test(&self) -> ARes<String> {
        let (cal, _) = self.load("", "").await?.ok_or(AErr::Other("the feed is empty".into()))?;
        let n = cal.0.text("X-WR-CALNAME");
        Ok(if n.is_empty() { format!("Calendar feed, {} events", cal.events().count()) } else { n.to_string() })
    }
}
