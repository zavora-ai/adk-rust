- **GPT-Live SIP telephony with DTMF** (`adk-realtime`, `openai-live`, which now implies
  `telephony`): `incoming_live_call` reads the `live.transport.incoming` webhook;
  `LiveSessions::accept_call`, `reject_call`, `refer_call`, `hang_up_call` and `create_sip`
  control inbound and outbound calls, the latter through a `SipTrunk`. `OpenAILiveModel` is a
  `CallAnswerer`, `LiveSipDialer` an `OutboundDialer`, and `LiveSipCall` a `CallControl` that
  sends DTMF over the call's sideband (`LiveSession::send_dtmf`). Call progress arrives as
  `LiveEvent::CallProgress` with the new `telephony::CallProgress`.
