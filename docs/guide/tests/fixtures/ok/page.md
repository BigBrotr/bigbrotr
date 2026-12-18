# Page

Inline commands are parsed too: `bigbrotr config check --strict`; a placeholder is not: `bigbrotr relay show <url>`.

<!-- test: docs -->
```sh
bigbrotr --version
# a comment is no command
bigbrotr schema json \
  status
```

<!-- test: docs/guide/tests/fixtures/held.sh -->

```console
$ bigbrotr relay normalize wss://Relay.Example.com
wss://relay.example.com
```

```text
the output of a command, with no prompt
```
