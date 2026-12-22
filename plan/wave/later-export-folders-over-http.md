Title: Later: serve offers public export folders as static files, so DuckDB reads them over HTTP
Type: Task
Labels: later

Trigger: a user with no shell on the machine asks for bulk data of a public installation. `[serve] exports = "<folder>"` serves read-only, with range requests, the folders whose manifest says `"access_mode": "public"`; a new row of `docs/spec/product.md#outbound`, off by default. Source: `docs/spec/api.md#export`.
