- **A string `error.code` survives decoding** (`adk-gemini`): `ClientError::ErrorInResponse`
  keeps an error object's string `code`, such as a Decisions block's `safety`, in `status` when
  the object has no `status`, instead of dropping it.
