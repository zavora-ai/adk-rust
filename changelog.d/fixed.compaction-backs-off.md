- **Failing history summaries back off** (`adk-runner`): the wait before another in-run
  compaction doubles after each summary that fails or does not shrink the history, up to eight
  times `overlap_event_count` entries, instead of staying at that count. Background compaction
  waits too: it wrote a summary at every model call once a request was past the threshold, and
  started another as soon as one had failed.
