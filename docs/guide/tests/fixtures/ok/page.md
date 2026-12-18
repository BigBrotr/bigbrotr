# Page

Inline commands are parsed too: `bigbrotr config check --strict`; a placeholder is not: `bigbrotr relay show <url>`.

<!-- test: docs -->
```sh
bigbrotr --version
# a comment is no command
bigbrotr schema json \
  status
```

<!-- test: v1.0-restore.sh -->

```console
$ ./bigbrotr config check > /dev/null
```

```text
the output of a command, with no prompt
```
