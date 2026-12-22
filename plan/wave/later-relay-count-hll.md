Title: Later: the archive relay answers COUNT with the HyperLogLog value of NIP-45 for follower and reaction counts
Type: Task
Labels: later

Trigger: a client developer asks to merge the counts of an archive with those of other relays. The count of the kind 3 lists that name a key, and of the kind 7 events that name an event, get `hll` beside the exact `count`: 256 registers from the pubkey bytes, one aggregate. Source: `docs/spec/product.md#releases`.
