- **Keyword memory finds the answer to an ordinary question** (`adk-memory`): on SQLite and
  PostgreSQL an entry had to contain every word of the query, so "What does my dog eat?" found
  nothing about the dog. Every keyword backend now matches any significant word, leaving out
  English function words, and ranks by the share of them an entry contains, then by age;
  `min_score` applies to that share on SQLite and PostgreSQL too. Existing databases need no
  migration. Deleting by query still requires every word. MongoDB and Neo4j receive words only,
  so punctuation in a question is no longer read as search syntax or refused.
- **A search conformance check for memory backends** (`adk-memory`):
  `conformance::ordinary_questions_find_their_answers` and
  `keyword_scores_are_shares_of_the_question`, which every built-in backend's tests call.
