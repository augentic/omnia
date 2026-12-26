//! One request crosses the boundary intact under a `hosts` grant of
//! `*.npmjs.org`, `api.cursor.sh` and `*.models.test:443`, and the host
//! refuses every other before the backend runs.
//!
//! - `generation`, a tool and a worker grant reach the backend intact. An
//!   effort level the host does not know reaches it by its name.
//! - Worker egress reaching past the `hosts` grant is `denied`. Egress names
//!   no port, so a grant of one port of a host covers none of it.
//! - A malformed request is `invalid`, at the host or at the SDK. The host
//!   checks a worker grant's shape before the `hosts` grant.
//! - Over the raw bindings, a nested directory descriptor is not an
//!   authorized mount root, and a lend of it is `denied`.

use omnia_sdk::model::{Effort, Generation, Request, Tool, WorkerGrant, types};
use omnia_sdk::wit_stream;
use test_programs::{lookup, raw_model, raw_request, user, verdict_format};
use wasip3::filesystem::preopens;
use wasip3::filesystem::types::{DescriptorFlags, OpenFlags, PathFlags};

omnia_sdk::command::export!(scenario);

async fn scenario() {
    shape().await;
    egress_denied().await;
    refused_requests().await;
    nested_root().await;
}

async fn shape() {
    let reply = Request::builder()
        .messages(vec![user("hi")])
        .generation(Generation {
            temperature: Some(0.25),
            max_tokens: Some(32),
            effort: Some(Effort::Other("max".to_owned())),
            ..Generation::default()
        })
        .tools(vec![tool("docs", "{}")])
        .workspace(".")
        .worker(WorkerGrant {
            egress: ["registry.npmjs.org", "*.cdn.npmjs.org", "api.cursor.sh"]
                .map(str::to_owned)
                .into(),
            read: vec!["~/.nvm/versions/node".to_owned()],
            env: vec![("VOLTA_HOME".to_owned(), "~/.volta".to_owned())],
        })
        .build()
        .complete()
        .await
        .expect("the completion runs")
        .expect("the model answers");
    assert_eq!(reply.answer, "hi");
}

async fn egress_denied() {
    for entry in ["*.cursor.sh", "npmjs.com", "*.org", "api.models.test"] {
        let error = worker(egress(entry)).complete().await.expect_err("the egress is refused");
        assert_eq!(error.code(), "denied", "egress `{entry}`: {error:?}");
        assert!(error.description().contains(entry), "egress `{entry}`: {error:?}");
    }
}

async fn refused_requests() {
    let empty = Request::builder().messages(vec![]).build();
    assert_eq!(refused(empty).await, "empty request");

    let blank = Request::builder().messages(vec![user("   ")]).build();
    assert_eq!(refused(blank).await, "empty request");

    let reserved =
        Request::builder().messages(vec![user("hi")]).tools(vec![tool("read", "{}")]).build();
    assert!(refused(reserved).await.contains("reserved tool name"));

    let repeated =
        Request::builder().messages(vec![user("hi")]).tools(vec![lookup(), lookup()]).build();
    assert!(refused(repeated).await.contains("duplicate tool name: lookup"));

    let bad_schema = Request::builder()
        .messages(vec![user("hi")])
        .tools(vec![tool("lookup", "not json")])
        .build();
    assert!(refused(bad_schema).await.contains("`lookup`"));

    let unparseable_schema =
        Request::builder().messages(vec![user("hi")]).format(verdict_format("not json")).build();
    assert!(refused(unparseable_schema).await.contains("not valid JSON"));

    // a worker grant nests in its lend, so the SDK refuses one without
    let unlent =
        Request::builder().messages(vec![user("hi")]).worker(egress("registry.npmjs.org")).build();
    assert_eq!(refused(unlent).await, "a worker grant requires a workspace lend");

    for (entry, what) in [
        ("10.0.0.1", "is an IP literal"),
        ("[::1]", "is an IP literal"),
        ("registry.npmjs.org:443", "carries a port"),
        ("https://registry.npmjs.org", "carries a scheme"),
        ("registry.npmjs.org/path", "carries a path"),
        ("2130706433", "ends in a numeric label"),
        ("*", "is not a host name"),
        ("bad_host", "is not a host name"),
        ("", "is not a host name"),
    ] {
        let detail = refused(worker(egress(entry))).await;
        assert!(detail.contains(what), "egress `{entry}`: {detail}");
    }

    for (entry, what) in [
        ("/opt/toolchains", "must be spelled `~/<path>`"),
        (".rustup", "must be spelled `~/<path>`"),
        ("~", "must be spelled `~/<path>`"),
        ("~/", "names the home itself"),
        ("~/.", "names the home itself"),
        ("~/./", "names the home itself"),
        ("~//", "names the home itself"),
        ("~/tools/../..", "holds `..`"),
        ("~/..", "holds `..`"),
        ("~//etc", "is not a plain `/`-separated path"),
        ("~/tools/", "is not a plain `/`-separated path"),
        ("~/./tools", "is not a plain `/`-separated path"),
        ("~/tools\\..\\..", "is not a plain `/`-separated path"),
    ] {
        let grant = WorkerGrant {
            read: vec![entry.to_owned()],
            ..WorkerGrant::default()
        };
        let detail = refused(worker(grant)).await;
        assert!(detail.contains(what), "read root `{entry}`: {detail}");
    }

    for name in ["1ST", "A=B", "", "RUST-LOG"] {
        let grant = WorkerGrant {
            env: vec![(name.to_owned(), "x".to_owned())],
            ..WorkerGrant::default()
        };
        let detail = refused(worker(grant)).await;
        assert!(detail.contains("is not an environment variable name"), "env `{name}`: {detail}");
    }
}

async fn nested_root() {
    let directories = preopens::get_directories();
    let root = directories
        .iter()
        .find(|(_, name)| name == ".")
        .map(|(dir, _)| dir)
        .expect("host mounts `.`");

    let nested = root
        .open_at(
            PathFlags::empty(),
            "nested".to_owned(),
            OpenFlags::DIRECTORY,
            DescriptorFlags::READ,
        )
        .await
        .expect("open nested dir");

    let grants = types::Grants {
        workspace: Some(types::WorkspaceGrant {
            location: types::Location {
                root: &nested,
                subpath: String::new(),
            },
            worker: None,
        }),
    };

    let model = raw_model().await;
    let (results, results_rx) = wit_stream::new();
    let error = model
        .complete(raw_request(vec![], grants), results_rx)
        .await
        .expect_err("nested descriptor is not a mount root");
    drop(results);
    assert!(
        matches!(error, types::Error::Denied(ref detail) if detail.contains("not an authorized mount")),
        "unexpected: {error:?}"
    );
}

async fn refused(request: Request) -> String {
    let error = request.complete().await.expect_err("the request is refused");
    assert_eq!(error.code(), "invalid", "unexpected: {error:?}");
    error.description().to_owned()
}

// a worker grant over the lent `.`, so the host's rules are what decide
fn worker(grant: WorkerGrant) -> Request {
    Request::builder().messages(vec![user("hi")]).workspace(".").worker(grant).build()
}

fn egress(entry: &str) -> WorkerGrant {
    WorkerGrant {
        egress: vec![entry.to_owned()],
        ..WorkerGrant::default()
    }
}

fn tool(name: &str, input_schema: &str) -> Tool {
    Tool {
        name: name.to_owned(),
        description: Some("a test tool".to_owned()),
        input_schema: input_schema.to_owned(),
    }
}
