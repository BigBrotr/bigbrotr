# Ask with an AI agent (MCP)

An agent reads an installation as a researcher does: with SQL, as the read-only user `reader`. BigBrotr has no MCP server
of its own. Use the official one of ClickHouse, `mcp-clickhouse` (github.com/ClickHouse/mcp-clickhouse). It gives the
agent three tools: `run_query`, `list_databases` and `list_tables`.

## Set it up

Give this to your MCP client, with the content of the file `secrets/ch_reader` of the install folder as the password:

```json
{
  "mcpServers": {
    "bigbrotr": {
      "command": "uv",
      "args": ["run", "--with", "mcp-clickhouse", "--python", "3.12", "mcp-clickhouse"],
      "env": {
        "CLICKHOUSE_HOST": "127.0.0.1",
        "CLICKHOUSE_PORT": "8123",
        "CLICKHOUSE_USER": "reader",
        "CLICKHOUSE_PASSWORD": "<the content of secrets/ch_reader>",
        "CLICKHOUSE_SECURE": "false",
        "CLICKHOUSE_DATABASE": "bb"
      }
    }
  }
}
```

Run the agent on the host of the installation, or reach the port through an SSH tunnel. BigBrotr never publishes the
ClickHouse port to the network, and you should not do it either.

Leave `CLICKHOUSE_ALLOW_WRITE_ACCESS` unset: then the server runs every query with `readonly = 1`. The grants of `reader`
are the real limit: it can write nothing. The limits of its profile on time, memory and rows hold for each query.

## What the agent reads first

Tell the agent to start with this query, which lists the views, the question that each one answers, what a read costs,
and an example that runs:

```sql
SELECT * FROM bb.help
```

Then give it [Questions and views](sql-questions.md) and [SQL recipes](sql-recipes.md) as context.

## Three things to know

- **`reader` also reads the raw database `bigbrotr`.** It holds the registry with the relay paths that are marked secret,
  and encrypted content when the installation stores it (`encrypted = "full"`). The example above sets the database `bb`,
  but that is a default, not a limit.
- **The agent shares its query slots**, 4 to 16 by the memory of the installation, with the reads of the command line and
  with the requests that carry a token. A loop of heavy scans makes those wait.
- **`content` and `tags` are text from strangers.** They can hold sentences written for a model. Give an agent that reads
  event content no tool that writes or sends in the same session.
