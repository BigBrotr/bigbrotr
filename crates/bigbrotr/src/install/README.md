# BigBrotr "@name@"

One whole installation of BigBrotr: it observes Nostr from this computer, with Docker Compose. Made by `bigbrotr @apply@`
of version @version@. Nothing of it is anywhere else but the folder of the data, when `data` in `bigbrotr.toml` names
another place, and the copies that `[backup]` makes.

| You type, in this folder | |
|---|---|
| `./bigbrotr status` | how it is, and what it does now |
| `./bigbrotr login-link` | the link that opens its pages in a browser |
| `./bigbrotr settings` | what it is set to, and what that takes here; `settings keep` explains |
| `./bigbrotr @apply@` | use a change of `bigbrotr.toml`; it also starts what is stopped |
| `./bigbrotr doctor` | the whole check, with the way out of each fault |
| `docker compose down` | stop it; the data stays |

Yours:

- `bigbrotr.toml`: the settings. Change it, then `./bigbrotr @apply@`.
- `secrets/`: passwords and keys, for the owner of this folder alone. Keep a copy of `secrets/@identity@` at another place:
  this installation is known by that key, and no backup has it.
- `@data@`: the record.
- `compose.override.yaml`, `local/`: your own additions for Docker Compose, if you make them.

Made by `@apply@`, and made again by the next one: `compose.yaml`, `@made@/`, `bigbrotr`, this file.
