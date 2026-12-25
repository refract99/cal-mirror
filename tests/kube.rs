//! The Kubernetes secret provider against a stand-in for the API server.
use axum::extract::{Path, State};
use axum::routing::get;
use axum::Json;
use base64::Engine;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

type Data = Arc<Mutex<Value>>;

#[tokio::test]
async fn secrets_are_read_and_updated_in_their_own_namespace() {
    let data: Data = Arc::new(Mutex::new(json!({ "refresh_token": "old\n", "client_id": "c" })));
    let show = |d: &Value| {
        let b: serde_json::Map<String, Value> =
            d.as_object().unwrap().iter().map(|(k, v)| (k.clone(), base64::prelude::BASE64_STANDARD.encode(v.as_str().unwrap()).into())).collect();
        Json(json!({ "apiVersion": "v1", "kind": "Secret", "metadata": { "name": "google" }, "data": b }))
    };
    let app = axum::Router::new()
        .route(
            "/api/v1/namespaces/cal-mirror/secrets/{name}",
            get(move |Path(n): Path<String>, State(d): State<Data>| async move {
                if n == "google" {
                    Ok(show(&d.lock().unwrap()))
                } else {
                    Err((
                        axum::http::StatusCode::NOT_FOUND,
                        Json(json!({ "kind": "Status", "apiVersion": "v1", "status": "Failure", "reason": "NotFound", "message": "no", "code": 404 })),
                    ))
                }
            })
            .patch(move |State(d): State<Data>, Json(p): Json<Value>| async move {
                assert_eq!(p.as_object().unwrap().keys().collect::<Vec<_>>(), ["stringData"], "nothing but values is changed");
                let mut d = d.lock().unwrap();
                for (k, v) in p["stringData"].as_object().unwrap() {
                    d[k] = v.clone();
                }
                show(&d)
            }),
        )
        .with_state(data);
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    let dir = tempfile::tempdir().unwrap();
    let f = dir.path().join("config");
    std::fs::write(&f, format!("apiVersion: v1\nkind: Config\ncurrent-context: t\nclusters: [{{name: t, cluster: {{server: 'http://{addr}'}}}}]\nusers: [{{name: t, user: {{token: x}}}}]\ncontexts: [{{name: t, context: {{cluster: t, user: t, namespace: cal-mirror}}}}]\n")).unwrap();
    std::env::set_var("KUBECONFIG", &f);
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let s = cal_mirror::secrets::SecretStore::new(&cal_mirror::config::Secrets {
        provider: "kubernetes".into(),
        namespace: "cal-mirror".into(),
        path: String::new(),
    })
    .await
    .unwrap();
    assert_eq!(s.get("cal-mirror/google").await.unwrap()["refresh_token"], "old", "a trailing newline from kubectl is no part of the value");
    s.update("cal-mirror/google", [("refresh_token".to_string(), "new".to_string())].into()).await.unwrap();
    let v = s.get("cal-mirror/google").await.unwrap();
    assert_eq!((v["refresh_token"].as_str(), v["client_id"].as_str()), ("new", "c"));
    assert_eq!(s.get("cal-mirror/none").await.unwrap_err().to_string(), "the secret cal-mirror/none does not exist");
    assert!(s.get("kube-system/google").await.unwrap_err().to_string().contains("only secrets in the namespace"));
    for bad in ["google", "a/b/c", "../x/y", "cal-mirror/..", ""] {
        assert!(s.get(bad).await.is_err());
    }
}
