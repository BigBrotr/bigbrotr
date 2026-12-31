use super::*;

// Property: the clients of the pieces of a window copy no id of the local set, so collect counts it once, at 40 B an
// id. Source of truth: 8 B of `created_at` and 32 B of id, and the addresses that each client and its negentropy
// instance read. Hostile: an id twice, in a `Vec` with more room than ids.
#[test]
fn pieces_read_the_local_set_in_place() {
    let mut ids = Vec::with_capacity(5_000);
    ids.extend((0..1_000).map(|t| (t, EventId([7; 32]))));
    ids.push((0, EventId([7; 32])));
    let local = Local::from(ids);
    assert_eq!((local.0.len(), local.0.capacity()), (1_000, 1_000));
    assert_eq!(size_of_val(local.0.as_slice()), 40 * 1_000);
    let set = local.0.as_ptr_range();
    let clients: Vec<Client> = (0..4)
        .map(|k| Window {
            t_from: k * 250,
            t_to: (k + 1) * 250,
        })
        .map(|w| Client::new(w, local.clone(), 500_000, KEPT_MAX).unwrap())
        .collect();
    for client in &clients {
        let piece = client.local.ids().as_ptr_range();
        assert_eq!(client.local.at.len(), 250);
        assert!(set.start <= piece.start && piece.end <= set.end);
    }
    // The set of this test, and for each client its own reference and that of its instance.
    assert_eq!(Arc::strong_count(&local.0), 1 + 2 * clients.len());
}
