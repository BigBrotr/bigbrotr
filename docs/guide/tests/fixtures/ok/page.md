# Page

Inline commands are parsed too: `bigbrotr settings --all`; a placeholder is not: `bigbrotr relay show <url>`.

<!-- test: docs -->
```sh
bigbrotr --version
# a comment is no command
bigbrotr schema json \
  status
```

<!-- test: held.sh -->

```console
$ ./bigbrotr settings > /dev/null
```

<!-- test: run:install -->
```sh
docker compose up -d
```

```text
the output of a command, with no prompt
```
