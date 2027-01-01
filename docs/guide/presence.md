# Has a relay this event?

BigBrotr answers for one event, one relay and one moment. It says "not found" only with a proof.

| Word | It means | The proof |
|---|---|---|
| `found` | the relay has the event | it sent the event: live, among the events of a time, or when it was asked for the id |
| `id only` | the relay has the id, and was not asked for the text, because the event was here already | its list of ids (NIP-77) |
| `older version` | of an event that a newer one replaces: the newest version on the relay is before this one | that version |
| `newer version` | the relay has a newer version than this one, as the protocol asks | that version |
| `no longer found` | the relay had it, and at the last check it had not | both |
| `not found` | the relay was asked, and does not have it | a complete answer without the event |
| `not checked` | nobody knows | |

**A complete answer** is one of three: the list of the ids of a time, all events of a time up to the end, or the answer to the
question for this id. An answer that the relay cut or refused proves nothing.

**Not checked** is every other case: the relay was not read for that time yet, it gives no answer, it refuses this installation, or
the kind is one that you do not keep.

## See the proofs

`./bigbrotr event note1… --relays --state not_found` lists the relays that do not have the event, each with the check that
says so and its time. `--state not_checked` lists the others, `--relay nos.lol` asks for one relay, and `--at 2026-11-30` for what
was known then.

`not found` is as old as its check: it says what was true then, not this second.
