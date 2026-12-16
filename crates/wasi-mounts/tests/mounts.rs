//! Directory lending through a real guest-to-guest call.

use omnia::{DeploymentBuilder, ExitStatus, Grants, GuestEntry, ManifestSource};
use omnia_test::host::{Backends, Deployment, Lent, ScriptedModel, scratch};
use omnia_wasi_model::WasiModel;
use omnia_wasi_mounts::WasiMounts;
use omnia_wasi_otel::WasiOtel;

use self::{
    mounts_lend_one_call as mounts_writer, mounts_lend_to_model as mounts_lend_integrations,
    mounts_lend_to_model as mounts_workspace_user,
};

test_programs::foreach_mounts!();

mod lending_runtime {
    use omnia_wasi_mounts::WasiMounts;
    use omnia_wasi_otel::{OtelDefault, WasiOtel};

    omnia::runtime!({
        mode: command,
        hosts: {
            WasiMounts: WasiMounts,
            WasiOtel: OtelDefault,
        },
    });
}

#[test]
fn mounts_lend_one_call() {
    let project = scratch();
    std::fs::create_dir(project.path().join("work")).expect("creating working directory");
    let manifest = Deployment::new()
        .guest("lender", test_programs::MOUNTS_LEND_ONE_CALL)
        .command("lender")
        .entry(writer("writer", writer_grants().mounts(["project"])))
        .mount(project.mount_as("project", true))
        .manifest()
        .expect("building the lending manifest");
    let status = lending_runtime::run(DeploymentBuilder::new().manifest(manifest))
        .expect("running lender and writer");
    assert_eq!(status, ExitStatus::SUCCESS);
    assert_eq!(
        std::fs::read_to_string(project.path().join("work/output")).expect("reading output"),
        "built"
    );
}

fn writer(name: &str, grants: Grants) -> GuestEntry {
    GuestEntry::new(name, test_programs::MOUNTS_WRITER).grants(grants)
}

fn writer_grants() -> Grants {
    Grants::none().interfaces(["wasi:cli", "wasi:clocks", "wasi:filesystem", "omnia-test:link"])
}

#[tokio::test]
async fn mounts_lend_denied() {
    let project = scratch();
    let code = scratch();
    std::fs::create_dir(project.path().join("work")).expect("creating working directory");
    let status = Deployment::new()
        .entry(
            GuestEntry::new("lender", test_programs::MOUNTS_LEND_DENIED).command().grants(
                Grants::none()
                    .interfaces(["wasi:*", "omnia:otel", "omnia:mounts", "omnia-test:link"])
                    .guests(["writer"])
                    .writable_mounts(["project"])
                    .mounts(["code"]),
            ),
        )
        .entry(writer("writer", writer_grants().mounts(["project"])))
        .mounts([project.mount_as("project", true), code.mount_as("code", true)])
        .run_host::<WasiMounts, _>(Backends::defaults().await)
        .await
        .expect("running the refusal scenarios");
    assert_eq!(status, ExitStatus::SUCCESS);
}

#[tokio::test]
async fn mounts_lend_concurrent() {
    let project = scratch();
    for side in ["east", "west"] {
        std::fs::create_dir(project.path().join(side)).expect("creating a directory to lend");
    }
    let status = Deployment::new()
        .guest("lender", test_programs::MOUNTS_LEND_CONCURRENT)
        .command("lender")
        .entry(writer("writer", writer_grants()))
        .mount(project.mount_as("project", true))
        .run_host::<WasiMounts, _>(Backends::defaults().await)
        .await
        .expect("running concurrent calls");
    assert_eq!(status, ExitStatus::SUCCESS);
}

#[tokio::test]
async fn mounts_lend_other_callers() {
    let project = scratch();
    std::fs::create_dir(project.path().join("work")).expect("creating working directory");
    let status = Deployment::new()
        .guest("lender", test_programs::MOUNTS_LEND_OTHER_CALLERS)
        .command("lender")
        .entry(writer("observer", writer_grants().guests(["writer"])))
        .entry(writer("writer", writer_grants()))
        .mount(project.mount_as("project", true))
        .run_host::<WasiMounts, _>(Backends::defaults().await)
        .await
        .expect("running direct and relayed calls");
    assert_eq!(status, ExitStatus::SUCCESS);
}

fn integration(scenario: &str) -> Deployment {
    Deployment::new()
        .guest("lender", test_programs::MOUNTS_LEND_INTEGRATIONS)
        .command("lender")
        .entry(
            GuestEntry::new("consumer", test_programs::MOUNTS_WORKSPACE_USER)
                .grants(Grants::none().interfaces(["*"]).guests(["component"])),
        )
        .args([scenario])
}

#[tokio::test]
async fn mounts_lend_to_model() {
    let project = scratch();
    for name in ["work", "read"] {
        std::fs::create_dir(project.path().join(name)).expect("creating model workspace");
    }
    let model = ScriptedModel::answering(["done", "unreached"])
        .writing(0, "output", "built")
        .writing(1, "output", "refused");
    let status = integration("model")
        .mount(project.mount_as("project", true))
        .run(Backends::defaults().await.model(model.clone()), |deployment| {
            deployment.host::<WasiMounts>()?.host::<WasiModel>()?.host::<WasiOtel>()?;
            Ok(())
        })
        .await
        .expect("running model completions");
    assert_eq!(status, ExitStatus::SUCCESS);
    model.assert_exhausted();
    assert_eq!(
        model.lent(),
        [
            Some(Lent::at(project.path().join("work"), true)),
            Some(Lent::at(project.path().join("read"), false)),
        ]
    );
    assert_eq!(project.read("work/output").as_deref(), Some(&b"built"[..]));
    assert_eq!(project.read("read/output"), None);
}

#[tokio::test]
async fn mounts_lend_no_code() {
    let project = scratch();
    let code = scratch();
    std::fs::create_dir(project.path().join("work")).expect("creating working directory");
    let component = std::fs::read(test_programs::MOUNTS_WRITER).expect("reading guest fixture");
    code.write("component.wasm", &component);
    project.write("work/component.wasm", &component);
    let deployment = integration("load")
        .mounts([project.mount_as("project", true), code.mount_as("code", false)]);
    let manifest = deployment.manifest().expect("integration manifest").plugin_paths(["code"]);
    let status = Deployment::from(ManifestSource::Inline(manifest))
        .args(["load"])
        .run(Backends::defaults().await, |deployment| {
            deployment.host::<WasiMounts>()?.host::<WasiModel>()?.host::<WasiOtel>()?;
            Ok(())
        })
        .await
        .expect("running loader refusals");
    assert_eq!(status, ExitStatus::SUCCESS);
}
