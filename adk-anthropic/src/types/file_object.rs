use serde::{Deserialize, Deserializer, Serialize};

/// A file object returned by the Files API.
///
/// It also reads the generally available shape: `size_bytes` fills `size`, an RFC 3339
/// `created_at` becomes a Unix timestamp, and a missing `purpose` is empty.
/// [`FileMetadata`] holds every field of that shape.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileObject {
    /// Unique file identifier.
    pub id: String,
    /// Original filename.
    pub filename: String,
    /// Unix timestamp of creation.
    #[serde(deserialize_with = "unix_or_rfc3339")]
    pub created_at: i64,
    /// File size in bytes.
    #[serde(alias = "size_bytes")]
    pub size: u64,
    /// Purpose of the file (e.g. "assistants"); empty when the API sends none.
    #[serde(default)]
    pub purpose: String,
}

/// Reads a Unix timestamp, or an RFC 3339 timestamp as its Unix seconds.
fn unix_or_rfc3339<'de, D: Deserializer<'de>>(deserializer: D) -> Result<i64, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Timestamp {
        Unix(i64),
        Text(String),
    }
    match Timestamp::deserialize(deserializer)? {
        Timestamp::Unix(seconds) => Ok(seconds),
        Timestamp::Text(text) => {
            time::OffsetDateTime::parse(&text, &time::format_description::well_known::Rfc3339)
                .map(time::OffsetDateTime::unix_timestamp)
                .map_err(serde::de::Error::custom)
        }
    }
}

/// A file's metadata, in the shape of the generally available Files API.
///
/// # Example
///
/// ```
/// use adk_anthropic::FileMetadata;
///
/// let file: FileMetadata = serde_json::from_value(serde_json::json!({
///     "id": "file_011CNha8iCJcU1wXNR6q4V8w",
///     "type": "file",
///     "filename": "report.pdf",
///     "mime_type": "application/pdf",
///     "size_bytes": 1024,
///     "created_at": "2026-12-01T10:00:00Z",
///     "downloadable": false,
///     "expires_at": null
/// }))?;
/// assert_eq!(file.size_bytes, 1024);
/// assert!(file.expires_at.is_none());
/// # Ok::<(), serde_json::Error>(())
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct FileMetadata {
    /// Unique file identifier.
    pub id: String,
    /// Original filename.
    pub filename: String,
    /// MIME type of the file.
    pub mime_type: String,
    /// File size in bytes.
    pub size_bytes: u64,
    /// RFC 3339 timestamp of creation.
    pub created_at: String,
    /// Whether the file can be downloaded: true only for files that skills or the code
    /// execution tool created.
    #[serde(default)]
    pub downloadable: bool,
    /// RFC 3339 timestamp at which the file is deleted, or `None` for a file without an
    /// expiry.
    #[serde(default)]
    pub expires_at: Option<String>,
}

/// The query of [`Anthropic::list_files_page`](crate::Anthropic::list_files_page): a page
/// token and size, or up to 100 file IDs.
///
/// # Example
///
/// ```
/// use adk_anthropic::FileListParams;
///
/// let first = FileListParams::new().with_limit(100);
/// let next = FileListParams::new().with_page("page_token_from_next_page");
/// let chosen = FileListParams::ids(["file_1", "file_2"]);
/// # let _ = (first, next, chosen);
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct FileListParams {
    /// The `next_page` token of the previous page.
    pub page: Option<String>,
    /// Files per page: 1 to 1000, 20 when unset.
    pub limit: Option<u32>,
    /// The files to return, at most 100; not combined with `page` or `limit`.
    pub ids: Vec<String>,
}

impl FileListParams {
    /// The first page, at the API's default size.
    pub fn new() -> Self {
        Self::default()
    }

    /// The files with these IDs, in one page; IDs the API does not know are left out.
    pub fn ids(ids: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self { ids: ids.into_iter().map(Into::into).collect(), ..Self::default() }
    }

    /// Continues from a previous page's `next_page` token.
    #[must_use]
    pub fn with_page(mut self, page: impl Into<String>) -> Self {
        self.page = Some(page.into());
        self
    }

    /// Sets the number of files per page.
    #[must_use]
    pub fn with_limit(mut self, limit: u32) -> Self {
        self.limit = Some(limit);
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn roundtrip() {
        let obj = FileObject {
            id: "file-abc123".to_string(),
            filename: "document.pdf".to_string(),
            created_at: 1700000000,
            size: 1024,
            purpose: "assistants".to_string(),
        };
        let json = serde_json::to_value(&obj).unwrap();
        assert_eq!(
            json,
            json!({
                "id": "file-abc123",
                "filename": "document.pdf",
                "created_at": 1700000000,
                "size": 1024,
                "purpose": "assistants"
            })
        );
        let deserialized: FileObject = serde_json::from_value(json).unwrap();
        assert_eq!(obj, deserialized);
    }

    #[test]
    fn the_generally_available_shape_fills_the_file_object() {
        let file: FileObject = serde_json::from_value(json!({
            "id": "file_011CNha8iCJcU1wXNR6q4V8w",
            "type": "file",
            "filename": "report.pdf",
            "mime_type": "application/pdf",
            "size_bytes": 1024,
            "created_at": "2023-11-14T22:13:20Z",
            "downloadable": false,
            "expires_at": null
        }))
        .unwrap();
        assert_eq!(
            file,
            FileObject {
                id: "file_011CNha8iCJcU1wXNR6q4V8w".to_string(),
                filename: "report.pdf".to_string(),
                created_at: 1_700_000_000,
                size: 1024,
                purpose: String::new(),
            }
        );
    }
}
