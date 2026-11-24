//! The client's methods that no other test reaches: reading the pause of everything.

mod support;

use downbeat_client::types::PauseRequest;
use support::{Database, with_api};

#[tokio::test]
async fn the_pause_of_everything_can_be_read() {
    let database = Database::fresh().await;
    let (_app, client) = with_api(&database).await;
    assert_eq!(client.everything_paused().await.unwrap(), None);

    client.pause_everything(&PauseRequest::new("maintenance").until_resumed()).await.unwrap();
    let paused = client.everything_paused().await.unwrap().expect("everything is paused");
    assert_eq!((paused.by.as_str(), paused.note.as_str()), ("local", "maintenance"));

    client.resume_everything().await.unwrap();
    assert_eq!(client.everything_paused().await.unwrap(), None);
}
