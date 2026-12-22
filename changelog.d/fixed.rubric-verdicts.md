- **Rubric graders answer every criterion** (`adk-eval`): the reply schema has one required key per
  criterion, and an incomplete reply is asked for once more instead of failing the criteria it left
  out. On `claude-haiku-5-5`, 16 of 18 grades of three criteria lacked a verdict before; none does
  now.
