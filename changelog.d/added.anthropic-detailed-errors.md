- **`Anthropic::with_detailed_errors`** (`adk-anthropic`): returns every HTTP error response
  as `Error::Api` with its status, `error_type`, message, request ID and `retry_after`. The
  request ID comes from the `request-id` header, or the body's `request_id` when the header is
  absent. `is_bad_request`, `is_authentication`, `is_permission`, `is_not_found`, `is_timeout`,
  `is_rate_limit` and `is_server_error` answer for `Error::Api` by status.
