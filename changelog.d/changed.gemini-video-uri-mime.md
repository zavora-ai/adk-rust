- **`Content::video_uri` always sends a MIME type** (`adk-gemini`, feature `interactions`): 3.0
  sent none; the type now comes from the URI's extension, and `video/mp4` for any other URI,
  YouTube links included. Whether the API takes `video/mp4` for a YouTube link is unconfirmed;
  `Content::video_uri_with_mime` sends another type.
