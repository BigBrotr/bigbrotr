Title: Later: each library crate makes the problem document of its own Error
Labels: later

`store::Error::problem()` beside `exit_code()` waits, because `ProblemDoc` is a type of `crates/bigbrotr` until #552 and the compile rule (`docs/spec/code.md#compile-rule`) covers a new variant with one arm and one `app` slot per open PR. Source: the spec answer to PR #1083; trigger: a second PR that adds an arm to `store_problem`, or the first `Error` of `census` or `jobs`.
