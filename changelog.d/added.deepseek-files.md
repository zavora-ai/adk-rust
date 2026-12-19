- **DeepSeek Files API** (`adk-model`, feature `deepseek`): `DeepSeekFiles` uploads (with
  `DeepSeekFilePurpose` and an optional lifetime of one hour to thirty days), lists, retrieves
  and deletes files. A `Part::FileData` whose `file_uri` is a file ID is sent as a `file` part:
  an image as `{"file": {"file_id": …}}`, a document as `{"file_id": …}`.
