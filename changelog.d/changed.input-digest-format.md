- **Input digests carry a version** (`adk-core`): `Receipt::digest_request`,
  `Receipt::digest_json`, `DecisionRequest::input_digest` and the threshold fingerprints
  return `v1:sha256:<hex>` (`Receipt::DIGEST_PREFIX`) over a documented canonical form that is
  the same in every process and on every platform, whatever the key order or number formatting
  of the request's JSON.
