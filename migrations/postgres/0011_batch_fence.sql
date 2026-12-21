-- online
-- The fence of the batch row (docs/spec/deploy.md#upgrade, "Two versions never write at the same time"): an epoch
-- transaction writes its batch row only while no session holds the schema lock in exclusive mode. The trigger takes
-- the schema lock ("bbschema", 0x6262736368656d61) in shared mode for its transaction, with no wait, before the row;
-- while a migrate holds it in exclusive mode the row is refused (55P03), so the epoch is not acknowledged and is sent
-- again. A transaction that wrote the row holds the shared mode to its end, so a migrate takes the lock only after it
-- (#1898). No role and no grant: the one role bigbrotr owns it (docs/spec/code.md#isolation).

CREATE FUNCTION batch_fence() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  IF NOT pg_try_advisory_xact_lock_shared(7089355634225016161) THEN
    RAISE EXCEPTION 'batch row refused: another session holds the schema lock in exclusive mode (a migrate applies)'
      USING ERRCODE = 'lock_not_available';
  END IF;
  RETURN NEW;
END
$$;

CREATE TRIGGER batch_fence BEFORE INSERT ON batch FOR EACH ROW EXECUTE FUNCTION batch_fence();
