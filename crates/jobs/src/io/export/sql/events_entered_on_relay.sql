-- An event is a row of the relay from the later of two days: its own and the first of a sighting there. So the folder
-- of a cut and the one of the next `--after` hold it once.
e.ins <= {as_of:UInt16}
      AND if(e.ins >= {first_ins:UInt16},
             (e.id, true) IN seen OR (e.id, false) IN seen,
             (e.id, true) IN seen AND (e.id, false) NOT IN seen)
