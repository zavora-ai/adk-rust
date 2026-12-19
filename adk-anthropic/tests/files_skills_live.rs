//! Live checks of the generally available Files and Skills endpoints. Require
//! `ANTHROPIC_API_KEY`; the nightly tier runs them with its secrets.

use adk_anthropic::{Anthropic, FileListParams};

fn client() -> Option<Anthropic> {
    std::env::var("ANTHROPIC_API_KEY").ok().map(|key| Anthropic::new(Some(key)).unwrap())
}

#[tokio::test]
#[ignore = "calls the Anthropic API; requires ANTHROPIC_API_KEY"]
async fn live_file_with_an_expiry_is_listed_by_id_and_deleted() {
    let Some(client) = client() else { return };
    let file = client
        .upload_file_with_expiry(b"adk live check".to_vec(), "text/plain", "live.txt", Some(3_600))
        .await
        .expect("upload");
    assert!(file.expires_at.is_some(), "an upload with an expiry reports expires_at");

    let fetched = client.get_file_metadata(&file.id).await.expect("metadata");
    assert_eq!(fetched.id, file.id);
    let page = client.list_files_page(&FileListParams::ids([file.id.clone()])).await.expect("ids");
    assert_eq!(page.data.len(), 1);
    assert!(page.next_page.is_none());
    let first = client.list_files_page(&FileListParams::new().with_limit(1)).await.expect("page");
    assert!(first.data.len() <= 1);

    client.delete_file(&file.id).await.expect("delete");
}

#[tokio::test]
#[ignore = "calls the Anthropic API; requires ANTHROPIC_API_KEY"]
async fn live_anthropic_skills_list_with_their_versions() {
    let Some(client) = client() else { return };
    let page = client.list_skills_page(None, Some(5), Some("anthropic")).await.expect("skills");
    if let Some(skill) = page.data.first() {
        assert_eq!(skill.source.source_type, "anthropic");
        let retrieved = client.retrieve_skill(&skill.id).await.expect("skill");
        assert_eq!(retrieved.id, skill.id);
        let versions =
            client.list_skill_versions(&skill.id, None, Some(1)).await.expect("versions");
        assert!(versions.data.len() <= 1);
    }
}
