- **Muse realtime ASR counts Ogg Opus audio from the stream's start** (`adk-model`): with
  `AsrEncoding::OggOpus`, the audio sent is measured from the first audio page's starting
  position less the `OpusHead` pre-skip, summed over chained streams, and bytes that begin no
  page are skipped to the next `OggS` capture pattern. A capture resumed at a large granule
  position no longer stalls the pacer or overbills, and a damaged page no longer freezes the
  count.
