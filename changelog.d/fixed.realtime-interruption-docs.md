- **The docs say what decides an interruption** (`adk-realtime`): `InterruptionDetection` was
  described as working, but no session reads it. Turn detection decides whether the user's speech
  interrupts the model, and `VadConfig::with_interrupt(false)` turns that off on OpenAI.
