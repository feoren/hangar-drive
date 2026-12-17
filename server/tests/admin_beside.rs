//! Admin commands open the data folder of a running server (`invite`, `status`, `pin`); they must
//! leave what it is working on alone.

mod common;

use common::*;
use hangar_drive_server::config::Config;
use hangar_drive_server::Deps;

/// Before, opening the store emptied the staging area, so an upload in flight ended with 500.
#[tokio::test]
async fn an_admin_command_leaves_uploads_in_flight_alone() {
    let name = "admin-beside-upload";
    let mut server = TestServer::start(name).await;
    let staged = server.app.store.staging_path().unwrap();
    std::fs::write(&staged, b"half an upload").unwrap();
    let dir = data_dir_of(name);
    let config = Config::from_lookup(|key| match key {
        "HANGAR_DRIVE_DATA_DIR" => Some(dir.clone().into_os_string()),
        "HANGAR_DRIVE_PUBLIC_URL" => Some(TEST_URL.into()),
        _ => None,
    })
    .unwrap();
    let (admin, _shutdown) = hangar_drive_server::open_app(
        &config,
        Deps {
            gc_job: false,
            ..Deps::default()
        },
    )
    .await
    .unwrap();
    assert!(staged.exists(), "the upload's file is still there");
    admin.db.close().await;
    server.stop().await.unwrap();

    // The next start of the server itself clears what a crash left behind.
    let restarted = hangar_drive_server::build(
        &config,
        Deps {
            gc_job: false,
            ..Deps::default()
        },
    )
    .await
    .unwrap();
    assert!(!staged.exists());
    restarted.app.db.close().await;
}
