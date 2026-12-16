//! Directory lending through a real guest-to-guest call.

use omnia::{ExitStatus, Grants, GuestEntry};
use omnia_test::host::{Backends, Deployment, scratch};
use omnia_wasi_mounts::WasiMounts;

use self::mounts_lend_one_call as mounts_writer;

test_programs::foreach_mounts!();

#[tokio::test]
async fn mounts_lend_one_call() {
    let project = scratch();
    std::fs::create_dir(project.path().join("work")).expect("creating working directory");
    let status = Deployment::new()
        .guest("lender", test_programs::MOUNTS_LEND_ONE_CALL)
        .command("lender")
        .entry(GuestEntry::new("writer", test_programs::MOUNTS_WRITER).grants(
            Grants::none().mounts(["project"]).interfaces([
                "wasi:cli",
                "wasi:clocks",
                "wasi:filesystem",
            ]),
        ))
        .mount(project.mount_as("project", true))
        .run_host::<WasiMounts, _>(Backends::defaults().await)
        .await
        .expect("running lender and writer");
    assert_eq!(status, ExitStatus::SUCCESS);
    assert_eq!(
        std::fs::read_to_string(project.path().join("work/output")).expect("reading output"),
        "built"
    );
}
