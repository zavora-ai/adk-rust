use serde::{Deserialize, Deserializer, Serialize};

/// Reads a missing or `null` descriptive field as its default, so a Skill whose label or
/// timestamps the API leaves empty still parses.
fn null_as_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Option::unwrap_or_default)
}

/// A skill object of the beta Skills API shape, which the deprecated `create_skill`,
/// `get_skill`, `update_skill` and `list_skills` methods return; [`Skill`] is the generally
/// available shape.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillObject {
    /// Unique skill identifier.
    pub id: String,
    /// Skill name.
    pub name: String,
    /// Skill description.
    pub description: String,
    /// Unix timestamp of creation.
    pub created_at: i64,
    /// Skill type (e.g. "custom" or "anthropic").
    #[serde(rename = "type")]
    pub skill_type: String,
}

/// A Skill, in the shape of the generally available Skills API.
///
/// # Example
///
/// ```
/// use adk_anthropic::Skill;
///
/// let skill: Skill = serde_json::from_value(serde_json::json!({
///     "id": "skill_01JAbcdefghijklmnopqrstuvw",
///     "type": "skill",
///     "created_at": "2024-10-30T23:58:27.427722Z",
///     "updated_at": "2024-10-30T23:58:27.427722Z",
///     "display_name": "Report writer",
///     "latest_version_id": "skillver_01",
///     "source": {"type": "custom"}
/// }))?;
/// assert_eq!(skill.source.source_type, "custom");
/// # Ok::<(), serde_json::Error>(())
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Skill {
    /// Unique skill identifier.
    pub id: String,
    /// ISO 8601 timestamp of creation; empty when the API sends none.
    #[serde(default, deserialize_with = "null_as_default")]
    pub created_at: String,
    /// ISO 8601 timestamp of the last update; empty when the API sends none.
    #[serde(default, deserialize_with = "null_as_default")]
    pub updated_at: String,
    /// Single-line label, at most 255 characters; taken from the SKILL.md frontmatter `name`
    /// when none was given at creation. Not unique; empty when the API sends none.
    #[serde(default, deserialize_with = "null_as_default")]
    pub display_name: String,
    /// The newest version, which `latest` references resolve to; empty when the API sends
    /// none.
    #[serde(default, deserialize_with = "null_as_default")]
    pub latest_version_id: String,
    /// Where the Skill comes from; an empty type when the API sends none.
    #[serde(default, deserialize_with = "null_as_default")]
    pub source: SkillSource,
}

/// Where a [`Skill`] comes from.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct SkillSource {
    /// `custom` (the workspace's own), `anthropic`, `anthropic_example` or `plugin`.
    #[serde(rename = "type")]
    pub source_type: String,
}

/// A version of a [`Skill`]: the files of one upload.
///
/// # Example
///
/// ```
/// use adk_anthropic::SkillVersion;
///
/// let version: SkillVersion = serde_json::from_value(serde_json::json!({
///     "id": "skillver_01",
///     "type": "skill_version",
///     "created_at": "2024-10-30T23:58:27.427722Z",
///     "description": "Writes weekly reports",
///     "name": "report-writer",
///     "skill_id": "skill_01JAbcdefghijklmnopqrstuvw"
/// }))?;
/// assert_eq!(version.name, "report-writer");
/// # Ok::<(), serde_json::Error>(())
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct SkillVersion {
    /// Unique version identifier; it addresses the version in paths and pins it in
    /// references.
    pub id: String,
    /// ISO 8601 timestamp of creation; empty when the API sends none.
    #[serde(default, deserialize_with = "null_as_default")]
    pub created_at: String,
    /// The description in the upload's SKILL.md; empty when the API sends none.
    #[serde(default, deserialize_with = "null_as_default")]
    pub description: String,
    /// The Skill's immutable kebab-case slug, also the top-level directory of its files.
    pub name: String,
    /// The Skill this version belongs to.
    pub skill_id: String,
}

/// A page of Skills from [`Anthropic::list_skills_page`](crate::Anthropic::list_skills_page).
pub type SkillPage = crate::types::Page<Skill>;

/// A page of versions from
/// [`Anthropic::list_skill_versions`](crate::Anthropic::list_skill_versions).
pub type SkillVersionPage = crate::types::Page<SkillVersion>;

/// One file of a Skill upload, sent as a `files[]` part named by its path.
///
/// Every file of an upload sits under one top-level directory, which holds `SKILL.md`.
///
/// # Example
///
/// ```
/// use adk_anthropic::SkillFile;
///
/// let files = vec![
///     SkillFile::new("report-writer/SKILL.md", "---\nname: report-writer\n---\n..."),
///     SkillFile::new("report-writer/template.md", "# Weekly report"),
/// ];
/// # let _ = files;
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct SkillFile {
    /// The path within the upload, such as `report-writer/SKILL.md`.
    pub path: String,
    /// The file's contents.
    pub data: Vec<u8>,
}

impl SkillFile {
    /// A file at `path` holding `data`.
    pub fn new(path: impl Into<String>, data: impl Into<Vec<u8>>) -> Self {
        Self { path: path.into(), data: data.into() }
    }
}

/// A reference to a skill for use in message requests.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillRef {
    /// The ID of the skill to reference.
    pub skill_id: String,
}

impl SkillRef {
    /// Create a new `SkillRef` with the given skill ID.
    pub fn new(skill_id: impl Into<String>) -> Self {
        Self { skill_id: skill_id.into() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn skill_object_roundtrip() {
        let obj = SkillObject {
            id: "skill-abc".to_string(),
            name: "Code Review".to_string(),
            description: "Reviews code for quality".to_string(),
            created_at: 1700000000,
            skill_type: "custom".to_string(),
        };
        let json = serde_json::to_value(&obj).unwrap();
        let deserialized: SkillObject = serde_json::from_value(json).unwrap();
        assert_eq!(obj, deserialized);
    }

    #[test]
    fn skill_ref_serialization() {
        let skill_ref = SkillRef::new("skill-123");
        let json = serde_json::to_value(&skill_ref).unwrap();
        assert_eq!(json, json!({"skill_id": "skill-123"}));
    }

    // The response samples of the Skills API reference (Create Skill, List Skills, Create
    // Skill Version, List Skill Versions).
    #[test]
    fn the_generally_available_skill_shapes_parse() {
        let skills: SkillPage = serde_json::from_value(json!({
            "data": [{
                "id": "skill_01JAbcdefghijklmnopqrstuvw",
                "created_at": "2024-10-30T23:58:27.427722Z",
                "display_name": "display_name",
                "latest_version_id": "latest_version_id",
                "source": {"type": "custom"},
                "type": "skill",
                "updated_at": "2024-10-30T23:58:27.427722Z"
            }],
            "next_page": "next_page"
        }))
        .unwrap();
        assert_eq!(skills.next_page.as_deref(), Some("next_page"));
        assert_eq!(
            skills.data,
            vec![Skill {
                id: "skill_01JAbcdefghijklmnopqrstuvw".to_string(),
                created_at: "2024-10-30T23:58:27.427722Z".to_string(),
                updated_at: "2024-10-30T23:58:27.427722Z".to_string(),
                display_name: "display_name".to_string(),
                latest_version_id: "latest_version_id".to_string(),
                source: SkillSource { source_type: "custom".to_string() },
            }]
        );

        let versions: SkillVersionPage = serde_json::from_value(json!({
            "data": [{
                "id": "id",
                "created_at": "2024-10-30T23:58:27.427722Z",
                "description": "description",
                "name": "name",
                "skill_id": "skill_01JAbcdefghijklmnopqrstuvw",
                "type": "skill_version"
            }],
            "next_page": null
        }))
        .unwrap();
        assert_eq!(versions.next_page, None);
        assert_eq!(
            versions.data,
            vec![SkillVersion {
                id: "id".to_string(),
                created_at: "2024-10-30T23:58:27.427722Z".to_string(),
                description: "description".to_string(),
                name: "name".to_string(),
                skill_id: "skill_01JAbcdefghijklmnopqrstuvw".to_string(),
            }]
        );
    }

    #[test]
    fn a_skill_with_null_descriptive_fields_still_parses() {
        let skill: Skill = serde_json::from_value(serde_json::json!({
            "id": "skill_01",
            "type": "skill",
            "created_at": null,
            "display_name": null,
            "latest_version_id": null,
            "source": null
        }))
        .unwrap();
        assert_eq!(
            skill,
            Skill {
                id: "skill_01".to_string(),
                created_at: String::new(),
                updated_at: String::new(),
                display_name: String::new(),
                latest_version_id: String::new(),
                source: SkillSource::default(),
            }
        );
        let version: SkillVersion = serde_json::from_value(serde_json::json!({
            "id": "skillver_01", "description": null, "name": "writer", "skill_id": "skill_01"
        }))
        .unwrap();
        assert_eq!((version.description.as_str(), version.name.as_str()), ("", "writer"));
    }
}
