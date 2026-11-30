- **Proxied bubblewrap sandboxes no longer fail at start** (`adk-sandbox`): under
  `NetworkAccess::Proxied` the listener helper raised the sandbox's loopback interface, and when
  it ran before bubblewrap's own setup bubblewrap exited with `loopback: Failed RTM_NEWADDR` and
  the program never ran. The helper now waits for bubblewrap to bring loopback up.
