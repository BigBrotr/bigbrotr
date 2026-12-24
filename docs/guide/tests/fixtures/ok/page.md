# Page

Inline commands are parsed too: `bigbrotr config check --strict`; a placeholder is not: `bigbrotr relay show <url>`.

<!-- test: docs -->
```sh
bigbrotr --version
# a comment is no command
bigbrotr schema json \
  status
```

<!-- test: v9.9-held.sh -->

```console
$ ./bigbrotr config check > /dev/null
```

<!-- test: run:install -->
```sh
docker compose up -d
```

```text
the output of a command, with no prompt
```
