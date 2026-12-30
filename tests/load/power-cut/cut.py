"""The guest side of the power-cut test (docs/spec/code.md#power-cut). As root, only inside its scratch machine.

  cut.py cuts FORM FS EPOCHS CUTS   ClickHouse takes epochs on FS over dm-log-writes; then a look at the disk after each
                                    acknowledgement and at CUTS points between them
  cut.py errors FS                  what syncfs says of a failed write and of a disk that hangs

FORM: history (a syncfs after the bodies of an epoch, before a row speaks for them, and one before its acknowledgement), once
(the second one alone: a control, as a cut in the middle of it can keep a session and take the bodies), live (the epoch whole in
PostgreSQL first, its inserts with no sync, a syncfs now and then), each (ClickHouse syncs each insert), none (no sync: the control, which must lose rows),
replace (history, with partitions replaced as prune does), merges (history, and no syncfs between a merge and the removal of
the parts that it replaced), merges-bare (the same, with merges that ClickHouse does not sync: a control too), exchange (a
statistics table goes in place by EXCHANGE TABLES, ClickHouse writes its definition again, and PostgreSQL, on a file system of
its own, says that it is there), exchange-bare (the same with no second write of the definition: a control).
"""

import ctypes, glob, json, os, random, re, select, shutil, struct, subprocess, sys, threading, time, urllib.error, urllib.parse, urllib.request
from concurrent.futures import ThreadPoolExecutor

LIVE, CUTS, SHARE, APART = "/mnt/live", "/cuts", "/share", "/mnt/postgres"
# XFS refuses a second mount of a file system that it knows, as is that of an image.
NOUUID = {"ext4": "", "xfs": ",nouuid"}
DATA, LOG, SPARE = "/dev/vdb", "/dev/vdc", "/dev/vdd"
SYNCED = "fsync_after_insert = 1, fsync_part_directory = 1"
TABLES = ("events sightings sessions id_index tags by_time by_author by_arrival collect_span session_span").split()
VIEWS = ("collect_span_of_sessions", "session_span_of_sessions")
BODIES, INS, T0 = 200, 20815, 1798000000000
MONTHS = [1262304000, 1696118400, 1704067200, 1709251200]
# The key of a body that a replace of its partition keeps.
KEPT = "cityHash64(id) % 2 = 0"
# The seconds that ClickHouse keeps the sources of a merge in these forms, in place of 480.
MERGES, LIFE = ("merges", "merges-bare"), 8
# With nothing that syncs, or not all: a cut of these takes rows, else it shows nothing.
CONTROLS = ("none", "merges-bare", "once", "exchange-bare")
EXCHANGES = ("exchange", "exchange-bare")
SYNCED_MERGE = "min_rows_to_fsync_after_merge = 1"
# What stands for the bytes of an epoch in the journal: 1 MB, as a full epoch of 2 s.
WHOLE = "(SELECT string_agg(sha512(int4send(g)), '') FROM generate_series(1, 16000) g)"


def sh(*command, check=True):
    done = subprocess.run(command, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    if check and done.returncode:
        raise SystemExit(f"{command}: {done.stdout}")
    return done.stdout.strip()


def dm(*command, check=True):
    # The guest has no udev, which dmsetup would wait for.
    return sh("dmsetup", "--noudevsync", *command, check=check)


# ClickHouse

CONFIG = """<clickhouse>
 <logger><level>warning</level><console>0</console><log>{log}</log></logger>
 <http_port>{port}</http_port><listen_host>127.0.0.1</listen_host>
 <path>{path}/</path><tmp_path>{path}/tmp/</tmp_path><user_files_path>{path}/user_files/</user_files_path>
 <mark_cache_size>100000000</mark_cache_size><max_server_memory_usage>3000000000</max_server_memory_usage>
 <background_pool_size>4</background_pool_size>
 <users><default><password/><networks><ip>127.0.0.1</ip></networks><profile>default</profile><quota>default</quota><access_management>1</access_management></default></users>
 <profiles><default/></profiles><quotas><default/></quotas>
 <user_directories><users_xml><path>{conf}</path></users_xml></user_directories>
 <storage_configuration><policies>
  <record><volumes><main><disk>default</disk></main></volumes></record>
  <derived><volumes><main><disk>default</disk></main></volumes></derived>
 </policies></storage_configuration>
 <merge_tree>
  <number_of_free_entries_in_pool_to_execute_mutation>5</number_of_free_entries_in_pool_to_execute_mutation>
  <number_of_free_entries_in_pool_to_lower_max_size_of_merge>2</number_of_free_entries_in_pool_to_lower_max_size_of_merge>
  <number_of_free_entries_in_pool_to_execute_optimize_entire_partition>6</number_of_free_entries_in_pool_to_execute_optimize_entire_partition>
  <max_suspicious_broken_parts>1000000</max_suspicious_broken_parts>
  <max_suspicious_broken_parts_bytes>1000000000000</max_suspicious_broken_parts_bytes>
 </merge_tree>
</clickhouse>"""


class Server:
    """ClickHouse without root, as in an installation."""

    def __init__(self, name, port, mount):
        self.port, self.log, conf = port, f"/tmp/{name}.log", f"/tmp/{name}.xml"
        with open(self.log, "w"):
            os.chmod(self.log, 0o666)
        with open(conf, "w") as f:
            f.write(CONFIG.format(port=port, path=f"{mount}/clickhouse", conf=conf, log=self.log))
        user = ["setpriv", "--reuid", "1000", "--regid", "1000", "--clear-groups"]
        self.process = subprocess.Popen(
            [*user, "clickhouse", "server", f"--config-file={conf}"], cwd="/tmp", stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL
        )

    def ask(self, sql, database="bigbrotr", timeout=600):
        # An epoch has no bound on its months (docs/spec/data.md#partitions).
        query = urllib.parse.urlencode({"database": database, "max_partitions_per_insert_block": 0})
        try:
            with urllib.request.urlopen(f"http://127.0.0.1:{self.port}/?{query}", sql.encode(), timeout=timeout) as r:
                return r.read().decode().strip()
        except urllib.error.HTTPError as e:
            raise RuntimeError(e.read().decode()[:400]) from None

    def is_up(self, limit=600):
        end = time.time() + limit
        while time.time() < end and self.process.poll() is None:
            try:
                return self.ask("SELECT 1", database="default", timeout=20) == "1"
            except (OSError, RuntimeError):
                time.sleep(0.5)
        return False

    def kill(self):
        self.process.kill()
        self.process.wait()

    def said(self):
        with open(self.log) as f:
            return [line[:300] for line in f if "DB::Exception" in line][-2:]


class Postgres:
    """PostgreSQL without root, with the settings that make a commit durable as they are by default."""

    def __init__(self, port, mount):
        self.port, data = port, f"{mount}/postgres"
        user = ["setpriv", "--reuid", "postgres", "--regid", "postgres", "--clear-groups"]
        programs = glob.glob("/usr/lib/postgresql/*/bin")[0]
        if not os.listdir(data):
            sh(*user, f"{programs}/initdb", "-D", data, "-U", "bb", "-A", "trust", "--no-locale", "-E", "UTF8")
        settings = ["-c", "listen_addresses=127.0.0.1", "-c", "unix_socket_directories="]
        self.process = subprocess.Popen(
            [*user, f"{programs}/postgres", "-D", data, "-p", str(port), *settings], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL
        )

    def ask(self, *statements, check=True):
        """The statements in one transaction."""
        psql = ["psql", "-h", "127.0.0.1", "-p", str(self.port), "-U", "bb", "-d", "postgres", "-qAt1", "-v", "ON_ERROR_STOP=1"]
        return sh(*psql, *(part for s in statements for part in ("-c", s)), check=check)

    def is_up(self, limit=300):
        end = time.time() + limit
        while time.time() < end and self.process.poll() is None:
            if self.ask("SELECT 1", check=False) == "1":
                return True
            time.sleep(0.5)
        return False

    def kill(self):
        self.process.send_signal(3)  # its children end with it
        self.process.wait()


class Journal:
    """Live: an epoch is in PostgreSQL before its inserts, and leaves it after a call that began when they had ended."""

    def __init__(self, sync):
        self.postgres, self.sync, self.begun, self.ended, self.kept = Postgres(29432, LIVE), sync, 0, 0, {}
        assert self.postgres.is_up(), "PostgreSQL did not start"
        self.postgres.ask("CREATE TABLE journal (epoch int PRIMARY KEY, whole bytea STORAGE EXTERNAL)")
        self.over, self.thread = threading.Event(), threading.Thread(target=self.calls)
        self.thread.start()

    def calls(self):
        pause = random.Random(2936)
        while not self.over.wait(pause.uniform(1, 9)):
            self.begun += 1
            self.sync()
            self.ended = self.begun

    def take(self, n):
        self.postgres.ask(f"INSERT INTO journal SELECT {n}, {WHOLE}")

    def acknowledge(self, n):
        self.kept[n] = self.begun + 1
        covered = [str(epoch) for epoch, call in self.kept.items() if call <= self.ended]
        self.postgres.ask(f"DELETE FROM journal WHERE epoch IN ({', '.join(covered) or 'NULL'})")
        self.kept = {epoch: call for epoch, call in self.kept.items() if str(epoch) not in covered}

    def end(self):
        self.over.set()
        self.thread.join()
        self.postgres.kill()


def halves():
    """The bytes of the first part of the disk, that of ClickHouse, and of the rest, that of PostgreSQL."""
    whole = int(sh("blockdev", "--getsize64", DATA))
    first = whole // 3 * 2 >> 20 << 20
    return first, whole - first


def exchanged(server, form, mark, epochs):
    """The step of a whole statistics table, again and again: PostgreSQL says which version is in place."""
    postgres = Postgres(29432, APART)
    assert postgres.is_up(), "PostgreSQL did not start"
    postgres.ask("CREATE TABLE state (done int)", "INSERT INTO state VALUES (0)")
    server.ask(f"CREATE TABLE whole (done UInt32) ENGINE = MergeTree ORDER BY done SETTINGS {SYNCED}, {SYNCED_MERGE}")
    sh("sync")
    mark("start")
    for n in range(1, epochs + 1):
        server.ask("CREATE TABLE whole_next AS whole")
        server.ask(f"INSERT INTO whole_next VALUES ({n})")
        server.ask("EXCHANGE TABLES whole_next AND whole")
        if form == "exchange":
            server.ask(f"ALTER TABLE whole MODIFY SETTING {SYNCED_MERGE}")
        postgres.ask(f"UPDATE state SET done = {n}")
        mark(f"ack-{n}")
        server.ask("DROP TABLE whole_next")
        time.sleep(1)
    postgres.kill()


def taken_back(server, port, image, fs):
    """What PostgreSQL says is in place, when the table is an earlier one."""
    mount = f"/mnt/{port}-postgres"
    os.makedirs(mount, exist_ok=True)
    sh("mount", "-o", f"loop,offset={halves()[0]}{NOUUID[fs]}", image, mount)
    postgres = Postgres(port + 100, mount)
    try:
        assert postgres.is_up(), "PostgreSQL did not start"
        said, there = int(postgres.ask("SELECT done FROM state")), int(server.ask("SELECT max(done) FROM whole"))
        return {"whole": f"{said} said, {there} there"} if there < said else {}
    finally:
        postgres.kill()
        sh("umount", "-d", mount, check=False)


def schema():
    """The tables of an epoch and their views, from the schema file of the product."""
    with open(f"{SHARE}/0001_record.sql") as f:
        text = f.read().replace("{restricted_kinds}", "4, 1059")
    for kind, name in [("TABLE", t) for t in TABLES] + [("MATERIALIZED VIEW", v) for v in VIEWS]:
        at = text.index(f"CREATE {kind} IF NOT EXISTS {name} ")
        yield name, re.search(r".*?;(?=\s*(--[^\n]*)?\n)", text[at:], re.S).group(0).rstrip(";")


def bodies(n, is_wide):
    """The bodies of epoch n, in 4 months; those of a wide epoch in 160."""
    month = "toUInt64(toUnixTimestamp(toDateTime('2020-01-01 00:00:00', 'UTC') + toIntervalMonth(i % 160)))" if is_wide else f"{MONTHS}[i % 4 + 1]"
    return (
        f"(SELECT number AS i, SHA256(concat('e{n}-', toString(i))) AS id, SHA256(concat('p{n}-', toString(i % 20))) AS pubkey, "
        f"{month} + {n} * 1000 + i AS created_at, [1, 7, 4, 1059, 30023][i % 5 + 1] AS kind FROM numbers({BODIES}))"
    )


def steps(n, is_wide=False):
    """The inserts of epoch n in the order of the chain (docs/spec/flow.md#epoch); those of one step run together."""
    of, at = bodies(n, is_wide), f"fromUnixTimestamp64Milli({T0 + n})"
    return [
        [
            f"INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) SELECT kind, pubkey, created_at, id, "
            f"concat(SHA256(concat(id, 'a')), SHA256(concat(id, 'b'))), [['t', concat('v', toString(i))]], "
            f"concat(hex(SHA512(id)), hex(SHA512(pubkey))), 256, 'full', {INS} FROM {of}",
            f"INSERT INTO by_arrival SELECT {T0 + n}, substring(id, 1, 8), kind, created_at, substring(pubkey, 1, 4) FROM {of}",
        ],
        [
            f"INSERT INTO sightings SELECT created_at, id, 17, 'live', 0, {at}, {INS}, kind FROM {of}",
            f"INSERT INTO id_index SELECT substring(id, 1, 8), created_at, kind, substring(pubkey, 1, 4) FROM {of}",
            f"INSERT INTO tags SELECT 't', concat('v', toString(i)), created_at, kind, substring(pubkey, 1, 4), substring(id, 1, 4) FROM {of}",
            f"INSERT INTO by_time SELECT kind, created_at, substring(id, 1, 8), substring(pubkey, 1, 4) FROM {of}",
            f"INSERT INTO by_author SELECT substring(pubkey, 1, 8), created_at, kind, substring(id, 1, 8) FROM {of}",
        ],
        [
            f"INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, ins, found, status) "
            f"SELECT {n} * 10 + number, {n}, 'anon', 'req', '{{}}', {n} * 1000, {n} * 1000 + 900 + number, {at}, "
            f"fromUnixTimestamp64Milli({T0 + n + 1000}), {INS}, 5, 'ok' FROM numbers(5)"
        ],
    ]


# The call


def syncer(folder):
    """Holds `folder` open and calls syncfs once for each line of its input; on a new descriptor for the line `new`."""
    libc = ctypes.CDLL(None, use_errno=True)
    held = os.open(folder, os.O_RDONLY | os.O_DIRECTORY)
    print("open", flush=True)
    for line in sys.stdin:
        fd = os.open(folder, os.O_RDONLY | os.O_DIRECTORY) if line == "new\n" else held
        print("ok" if libc.syncfs(fd) == 0 else os.strerror(ctypes.get_errno()), flush=True)


class Syncer:
    """A role as in its container: the folder mounted read-only in a mount namespace of its own, no root, no capability."""

    def __init__(self, mount):
        script = (
            f"mkdir -p /run/disk && mount --bind {mount}/disk /run/disk && mount -o remount,bind,ro /run/disk && "
            "! touch /run/disk/x 2>/dev/null && exec setpriv --reuid 1234 --regid 1234 --clear-groups --bounding-set=-all "
            f"--no-new-privs python3 {SHARE}/cut.py syncer /run/disk"
        )
        self.process = subprocess.Popen(["unshare", "-m", "sh", "-c", script], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
        self.lock = threading.Lock()
        assert self.answer() == "open"

    def send(self, line="held"):
        self.process.stdin.write(line + "\n")
        self.process.stdin.flush()

    def answer(self):
        return self.process.stdout.readline().strip()

    def call(self, line="held"):
        with self.lock:
            self.send(line)
            return self.answer()

    def has_answered(self):
        return bool(select.select([self.process.stdout], [], [], 0)[0])

    def end(self):
        self.process.stdin.close()
        self.process.wait()


# The disk


def make(fs, device):
    options = {
        "ext4": ["mkfs.ext4", "-q", "-F", "-E", "nodiscard,lazy_itable_init=0,lazy_journal_init=0"],
        "xfs": ["mkfs.xfs", "-q", "-f", "-K"],
    }[fs]
    sh(*options, device)


def device(name, table):
    dm("--noudevrules", "create", name, "--table", table)
    dm("mknodes", name)
    return f"/dev/mapper/{name}"


def mounted(name, table, fs, is_apart=False):
    """A file system `fs` on a new device `name` of device-mapper, at LIVE, with the folders of an installation; with
    `is_apart` two on that device, the second one, at APART, for PostgreSQL."""
    sh("wipefs", "-a", DATA)
    whole, postgres = device(name, table), LIVE
    places = {LIVE: whole}
    if is_apart:
        (first, rest), postgres = (size // 512 for size in halves()), APART
        places = {LIVE: device("engine", f"0 {first} linear {whole} 0"), APART: device("apart", f"0 {rest} linear {whole} {first}")}
    for place, on in places.items():
        os.makedirs(place, exist_ok=True)
        make(fs, on)
        sh("mount", on, place)
    for folder in ("clickhouse", "disk"):
        os.makedirs(f"{LIVE}/{folder}")
    os.chown(f"{LIVE}/clickhouse", 1000, 1000)
    os.makedirs(f"{postgres}/postgres", mode=0o700)
    shutil.chown(f"{postgres}/postgres", "postgres", "postgres")


def unmounted(name, is_apart=False):
    if is_apart:
        sh("umount", APART)
    sh("umount", LIVE)
    for each in ("engine", "apart", name) if is_apart else (name,):
        dm("remove", "--retry", each)


def entries(log):
    """The writes of dm-log-writes, in the order in which they became durable: number, place, size, mark, place in the log."""
    magic, _, count, sector = struct.unpack("<QQQI", os.pread(log, 28, 0))
    assert magic == 0x6A736677736872, hex(magic)
    at = sector
    for i in range(count):
        place, sectors, flags, length = struct.unpack("<QQQQ", os.pread(log, 32, at))
        size = 0 if flags & 4 else sectors * sector  # a discard has no data
        mark = os.pread(log, length, at + 32).rstrip(b"\0").decode() if flags & 8 else ""
        yield i, place * sector, size, mark, at + sector
        at += sector + size


def write(form, fs, epochs):
    """The epochs, on a disk whose log gets a mark at each acknowledgement. Returns the wide epochs."""
    sh("dd", "if=/dev/zero", f"of={LOG}", "bs=1M", "count=4", "conv=fsync")
    mounted("log", f"0 {sh('blockdev', '--getsz', DATA)} log-writes {DATA} {LOG}", fs, form in EXCHANGES)
    server, wide = Server("live", 29361, LIVE), set() if form == "replace" else {epochs // 2}
    assert server.is_up(), server.said()
    server.ask("CREATE DATABASE bigbrotr", database="default")
    for name, ddl in () if form in EXCHANGES else schema():
        ddl = ddl if form == "each" else ddl.replace(SYNCED, SYNCED.replace("1", "0"))
        server.ask(ddl.replace(SYNCED_MERGE, SYNCED_MERGE.replace("1", "0")) if form in ("none", "merges-bare") else ddl)
        if form in MERGES and name in TABLES:
            soon = f"old_parts_lifetime = {LIFE}, cleanup_delay_period = 1, cleanup_delay_period_random_add = 0, max_cleanup_delay_period = 2"
            server.ask(f"ALTER TABLE {name} MODIFY SETTING {soon}")
    syncer = Syncer(LIVE)

    def mark(name):
        dm("message", "log", "0", "mark", name)

    def sync():
        if form not in ("each", "none"):
            said = syncer.call()
            assert said == "ok", said

    journal = Journal(sync) if form == "live" else None
    syncer.call()
    if form in EXCHANGES:
        exchanged(server, form, mark, epochs)
    else:
        mark("start")
    with ThreadPoolExecutor(8) as pool:
        for n in () if form in EXCHANGES else range(1, epochs + 1):
            if journal:
                journal.take(n)
                mark(f"safe-{n}")
            for at, step in enumerate(steps(n, n in wide)):
                list(pool.map(server.ask, step))
                if at == 0 and form in ("history", "replace", *MERGES):
                    sync()
            journal.acknowledge(n) if journal else sync()
            mark(f"ack-{n}")
            if n % 5 == 0:
                for table in ("events", "sightings", "id_index", "sessions"):
                    server.ask(f"OPTIMIZE TABLE {table} FINAL")
                mark(f"merged-{n}")
                if form in MERGES:
                    time.sleep(LIFE + 5)
                    mark(f"removed-{n}")
            if form == "replace" and n % 2 == 0:
                parts = "SELECT DISTINCT partition_id FROM system.parts WHERE database = 'bigbrotr' AND table = 'events' AND active"
                for part in server.ask(parts).split():
                    server.ask("DROP TABLE IF EXISTS events_next")
                    server.ask("CREATE TABLE events_next AS events")
                    server.ask(f"INSERT INTO events_next SELECT * FROM events WHERE _partition_id = '{part}' AND {KEPT}")
                    sync()
                    server.ask(f"ALTER TABLE events REPLACE PARTITION ID '{part}' FROM events_next")
                    mark(f"replaced-{n}-{part}")
                time.sleep(3)  # ClickHouse removes the replaced parts
                mark(f"removed-{n}")
    if journal:
        journal.end()
    time.sleep(1)
    mark("end")
    syncer.end()
    server.kill()
    unmounted("log", form in EXCHANGES)
    return wide


def missing(server, form, acked, wide):
    """By table, the rows of the epochs 1..acked that are not there; for history, the bodies too that a row speaks for."""
    of = "(" + " UNION ALL ".join(f"SELECT * FROM {bodies(n, n in wide)}" for n in range(1, acked + 1)) + ")"

    def not_in(key, table, columns, where="1"):
        return f"SELECT count() FROM {of} WHERE {where} AND {key} NOT IN (SELECT {columns} FROM {table})"

    whole = "(kind, pubkey, created_at, id, concat(hex(SHA512(id)), hex(SHA512(pubkey))))"
    queries = {
        "events": not_in(whole, "events", "kind, pubkey, created_at, id, content", KEPT if form == "replace" else "1"),
        "sightings": not_in("(created_at, id)", "sightings", "created_at, id"),
        "tags": not_in("(created_at, substring(id, 1, 4))", "tags", "created_at, id4"),
        "sessions": f"SELECT {acked} * 5 - uniqExact(id) FROM sessions WHERE id < ({acked} + 1) * 10",
    }
    for table in ("by_arrival", "id_index", "by_time", "by_author"):
        queries[table] = not_in("(created_at, substring(id, 1, 8))", table, "created_at, id8")
    for table in ("collect_span", "session_span"):
        queries[table] = f"SELECT {acked} - uniqExact(relay) FROM {table} WHERE relay <= {acked}"
    if form == "each":  # maintain computes the others again after a start of the host (docs/spec/data.md#unclean-stop)
        synced = [name for name, ddl in schema() if SYNCED in ddl]
        queries = {table: query for table, query in queries.items() if table in synced}
    queries = queries if acked else {}
    if form in ("history", "once"):  # and of the epoch that the cut fell into, no row without what it speaks for
        n = acked + 1
        gone = f"(SELECT count() FROM {bodies(n, n in wide)} WHERE id NOT IN (SELECT id FROM events))"
        queries["a body with a sighting"] = "SELECT count() FROM sightings WHERE id NOT IN (SELECT id FROM events)"
        queries["a body with a session"] = f"SELECT if((SELECT count() FROM sessions WHERE intDiv(id, 10) = {n}) > 0, {gone}, 0)"
    lost = {}
    for table, query in queries.items():
        try:
            rows = int(server.ask(query))
        except RuntimeError as e:
            rows = str(e)
        if rows:
            lost[table] = rows
    return lost


def sent_again(server, port, mount, acked, wide):
    """A start of collect: each epoch of the journal is sent again. Returns what was missing before it."""
    postgres = Postgres(port + 100, mount)
    try:
        if not postgres.is_up():
            return {"no_start": ["PostgreSQL"]}
        gone = missing(server, "live", acked, wide) if acked else {}
        journal = postgres.ask(f"SELECT epoch FROM journal WHERE whole = {WHOLE} ORDER BY epoch").split()
        for query in (q for n in map(int, journal) for step in steps(n, n in wide) for q in step):
            server.ask(query)
        return {"journal": journal, "gone": gone}
    finally:
        postgres.kill()


def look(image, port, form, fs, acked, wide):
    """What a fresh ClickHouse finds on the disk `image`."""
    mount = f"/mnt/{port}"
    os.makedirs(mount, exist_ok=True)
    part = f",sizelimit={halves()[0]}" if form in EXCHANGES else ""
    sh("mount", "-o", f"loop{part}{NOUUID[fs]}", image, mount)
    server = Server(f"look-{port}", port, mount)
    try:
        if not server.is_up():
            return {"no_start": server.said()}
        if form in EXCHANGES:
            return {"lost": taken_back(server, port, image, fs)}
        broken = "SELECT concat(table, ' ', toString(count())) FROM system.detached_parts GROUP BY table ORDER BY table"
        return {
            **(sent_again(server, port, mount, acked, wide) if form == "live" else {}),
            "lost": missing(server, form, acked, wide) if acked or form in ("history", "once") else {},
            "broken": server.ask(broken).split("\n"),
            "check": [t for t in TABLES if server.ask(f"CHECK TABLE {t} SETTINGS check_query_single_value_result = 1") != "1"],
        }
    finally:
        server.kill()
        sh("umount", "-d", mount, check=False)


def cuts(form, fs, epochs, count):
    wide = write(form, fs, epochs)
    os.makedirs(CUTS, exist_ok=True)
    if not os.path.ismount(CUTS):
        make("xfs", SPARE)
        sh("mount", SPARE, CUTS)
    log = os.open(LOG, os.O_RDONLY)
    writes = list(entries(log))
    marks = {i: mark for i, _, _, mark, _ in writes if mark}
    first, last = (next(i for i, m in marks.items() if m == name) for name in ("start", "end"))
    between = random.Random(form + fs).sample([i for i in range(first + 1, last) if i not in marks], count)
    points = {i for i, m in marks.items() if i > first} | set(between)
    disk = os.open(f"{CUTS}/disk.img", os.O_RDWR | os.O_CREAT | os.O_TRUNC)
    os.ftruncate(disk, os.lseek(os.open(DATA, os.O_RDONLY), 0, os.SEEK_END))
    acked, looks = 0, []
    for i, place, size, mark, data in writes:
        done = 0
        while done < size:
            done += os.pwrite(disk, os.pread(log, min(size - done, 1 << 22), data + done), place + done)
        if mark.startswith("safe-" if form == "live" else "ack-"):
            acked = int(mark.split("-")[1])
        if i not in points:
            continue
        os.fsync(disk)
        image = f"{CUTS}/{i}.img"
        sh("cp", "--reflink=always", f"{CUTS}/disk.img", image)
        found = look(image, 29400 + len(looks) % 50, form, fs, acked, wide)
        os.unlink(image)
        looks.append({"form": form, "fs": fs, "write": i, "cut": marks.get(i, "between"), "acked": acked, **found})
        with open(f"{SHARE}/cuts.jsonl", "a") as f:
            f.write(json.dumps(looks[-1]) + "\n")

    def of(key):
        return sum(1 for found in looks if found.get(key) and found[key] != [""])

    tables = sorted({table for found in looks for table in found.get("lost", {})})
    print(
        f"{form} on {fs}: {len(looks)} cuts of {epochs} epochs, {len(looks) - count} at a mark and {count} between: {of('lost')} lost "
        f"rows{' of ' + ', '.join(tables) if tables else ''}, {of('no_start')} kept ClickHouse from its start, "
        f"{of('check')} failed CHECK TABLE, {of('broken')} left broken parts"
        + (f", {of('gone')} had lost rows before the journal was sent again" if form == "live" else ""),
        flush=True,
    )
    # A cut that takes nothing shows nothing: a control loses rows, and so does live before its journal is sent again.
    cut = of("lost") if form in CONTROLS else of("gone") if form == "live" else 1
    bad = form not in CONTROLS and (of("lost") or of("no_start") or of("check"))
    sys.exit(3 if bad or not cut else 0)  # any other code is an error of this test


def errors(fs):
    """A failed write is told once to each open folder, and only to one that was open before it; a hanging disk holds the call."""
    size = sh("blockdev", "--getsz", DATA)
    good, bad = f"0 {size} linear {DATA} 0", f"0 {size} flakey {DATA} 0 0 3600 1 error_writes"
    mounted("fails", good, fs)
    libc = ctypes.CDLL(None, use_errno=True)

    def becomes(table):
        dm("suspend", "--nolockfs", "--noflush", "fails")
        dm("load", "fails", "--table", table)
        dm("resume", "fails")

    file = os.open(f"{LIVE}/data", os.O_RDWR | os.O_CREAT)
    os.write(file, os.urandom(1 << 20))
    sh("sync")
    first, second = Syncer(LIVE), Syncer(LIVE)
    said = {"nothing failed": [first.call(), second.call()]}
    os.pwrite(file, os.urandom(1 << 20), 0)
    becomes(bad)
    libc.sync_file_range(file, ctypes.c_int64(0), ctypes.c_int64(0), 7)  # the writeback of the kernel, with nobody who waits
    becomes(good)
    said["open before the failed write, two calls"] = [first.call(), first.call()]
    said["open since after it"] = first.call("new")
    said["another one, open before it, two calls"] = [second.call(), second.call()]
    os.pwrite(file, os.urandom(1 << 20), 0)
    dm("suspend", "--nolockfs", "--noflush", "fails")
    first.send()
    time.sleep(5)
    hung = not first.has_answered()
    dm("resume", "fails")
    said["a disk that hangs for 5 s"] = ["no answer" if hung else "an answer", first.answer()]
    os.close(file)
    first.end()
    second.end()
    unmounted("fails")
    print(f"errors on {fs}: {json.dumps(said)}", flush=True)
    told = ["Input/output error", "ok"]
    assert list(said.values()) == [["ok", "ok"], told, "ok", told, ["no answer", "ok"]]


if __name__ == "__main__":
    if sys.argv[1] == "syncer":
        syncer(sys.argv[2])
    else:
        assert os.path.exists(SPARE) and "init=/init.sh" in open("/proc/cmdline").read(), "only inside the scratch machine"
        for module in ("dm-log-writes", "dm-flakey", "loop", "xfs", "ext4"):
            sh("modprobe", module)
        if sys.argv[1] == "cuts":
            cuts(sys.argv[2], sys.argv[3], int(sys.argv[4]), int(sys.argv[5]))
        else:
            errors(sys.argv[2])
