- **Muse Image 2 requests and the Video 2 client** (`adk-model`): `MuseImagesClient::generate_image`
  and `edit_images` take an `ImageRequest` with an exact size, `output_format`, up to ten input
  images sent as JSON `images` (`MuseMediaReference`), `n` up to 10 and `safety_identifier`, and
  return an `ImageResult` with the served format and size. `MuseVideosClient` creates, polls,
  waits for and downloads `muse-video-2.0` videos from a `VideoRequest` (reference images,
  videos and audio, duration, ratio, moderation, `safety_identifier`), metered at $0.08 per
  requested second. A content-policy block (`block_reasons`) is `model.policy_stop` and is never
  retried. Requests outside the documented limits are refused before sending. Every Images
  request now has a ten-minute total timeout.
