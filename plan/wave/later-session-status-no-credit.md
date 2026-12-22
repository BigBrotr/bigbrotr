Title: Later: the session status budget becomes no_credit, and the problem budget-spent becomes probe-limit
Type: Task
Labels: later

Trigger: the settle of the logical model at the tag `0.10.0`. "budget" means the read limit of one request; the session status `budget` (the governor stopped the session) and the problem type `budget-spent` of a probe use it for two other limits. Source: `docs/spec/README.md#vocabulary` (session status).
