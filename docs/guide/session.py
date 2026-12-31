"""docs/guide/check --run-image: the blocks <!-- test: run:<name> --> of the guide on an installation.

The blocks of one name are one session, in the order of SUMMARY.md: one shell on a terminal, in a folder of its own, as
an operator types them. The services are those of the release compose.yaml, with the image of the run. No session
reaches a relay: the seed list of the run holds names that no resolver knows. Standard library only.

The session `install` begins with the short line, on a copy of the site, and `hand` types the long line of the same page:
the two folders have to be the same (docs/spec/deploy.md#one-line).
"""

import contextlib
import http.server
import json
import os
import pty
import re
import select
import shlex
import signal
import socket
import subprocess
import tempfile
import threading
import time
from pathlib import Path

import answers
import guide

# What the short line of the pages downloads.
SCRIPT = "https://bigbrotr.com/install"
# The registry of release.yml: an image has its digest from a push.
REGISTRY = "registry:3@sha256:5632e29d4a6e320ed59c1a137df0eb5180f5902d27f737f7ff0e337b5c4efa04"
# As many names as the smallest installation of the guide takes (seeds:20), each with its share of the events.
SEEDS = "# date: 2026-12-14\n# network_rate: 3000000\n# relays_per_event: 9.69\n" + "".join(
    "wss://seed%d.example.net  # %.3f %.2f\n" % (n, 0.03 * n, 1 + 0.02 * n) for n in range(1, 21))
# What the operator of a session answers to the questions of init: the best relays of the seed list, 20 of them, every
# field, 7 days, the memory that they need.
ANSWERS = ["2", "", "", "7d", ""]
PROMPT = re.compile(r"\[[^\]\n]*\] $")
# A command that runs init, and so asks its questions.
ASKS = re.compile(r"\binit\b|/install \| sh")
# What is of one run of init: the sum and the public half of a secret, the sum of a file with one of these, the day, and
# what the host has free at that moment.
OWN = re.compile(r"(?<!sha256:)\b[0-9a-f]{64}\b|\bnpub1[0-9a-z]+|(?<=toml[: ])[0-9a-f]{8}|(?<=secrets:)[0-9a-f]{8}"
                 # The hash of what ClickHouse starts with, which has the sum of each password; the files of it are compared.
                 r"|(?<=BIGBROTR_APPLIED: \")[0-9a-f]{16}\b|(?<= clickhouse:)[0-9a-f]{16}\b"
                 r"|(?<= on )\d{4}-\d\d-\d\d|[\d.]+ GB available|[\d.]+ [GT]B free")
# restore asks for the id of the backup that it names above the question.
CONFIRM = re.compile(r"Type the backup id to confirm: $")
BACKUP = re.compile(r"\d{4}-\d\d-\d\dT\d{4}Z")
# A command that reads what a person pastes: cat > secrets/notify_url
PASTED = re.compile(r"cat > (secrets/\w+)")
# A hang guard for a whole session, never a wait.
SESSION_TIMEOUT = 1800
MARK = "\x1e"
# The public name of the pages. No name of an example has a certificate, so the Caddy of a session signs its own one.
DOMAIN = "bigbrotr.example.org"
# Runs a `curl` line as it is typed, keeps its answer in a file and prints it: ask FILE STATUSES curl ... A new token is in
# force after some seconds and a proxy answers after some, so the line is typed again while it gets another status.
ASK = r"""ask() {
  local file=$1 statuses=$2 got; shift 2
  for _ in {1..60}; do
    got=$("$@" -o "$file" -w '%{http_code}') || true
    [[ " $statuses " == *" $got "* ]] && break
    sleep 1
  done
  cat "$file"; echo
  printf %s "$got" > "$file.status"
  [[ " $statuses " == *" $got "* ]] || { echo "the answer has the status $got, not $statuses"; return 1; }
}"""


def docker(*args, text=None):
    r = subprocess.run(["docker", *args], input=text, capture_output=True, text=True)
    if r.returncode != 0:
        raise SystemExit("docker %s: %s" % (" ".join(args[:3]), r.stderr.strip()[-2000:]))
    return r.stdout.strip()


def tags_of(image):
    return set(docker("image", "inspect", image, "--format", "{{range .RepoTags}}{{println .}}{{end}}").split())


@contextlib.contextmanager
def release_image(image, root, work):
    """The image that init of a session runs, and how each image name of this build begins: IMAGE in the form of a
    release (deploy/release-images) at a registry of 127.0.0.1, with the seed list of the sessions."""
    registry = docker("run", "-d", "--rm", "-p", "127.0.0.1::5000", REGISTRY)
    repository = "%s/bigbrotr" % docker("port", registry, "5000/tcp").split("\n")[0]
    # The name that install.sh makes: it takes no version of another form.
    released = "%s:%s" % (repository, guide.workspace_version(root))
    try:
        files = work / "image"
        files.mkdir()
        (files / "seeds.txt").write_text(SEEDS, encoding="utf-8")
        docker("build", "--quiet", "--tag", repository + ":guide-runtime", "--file", "-", str(files), text=(
            "FROM %s\nCOPY seeds.txt /etc/bigbrotr/seeds.txt\nENV BIGBROTR_SEEDS=/etc/bigbrotr/seeds.txt\n" % image))
        release = work / "release"
        release.mkdir()
        subprocess.run([str(root / "crates/bigbrotr/src/deploy/release-images"), repository, "guide",
                        guide.workspace_version(root), str(release)], check=True, stdout=subprocess.DEVNULL)
        docker("tag", repository + ":guide", released)
        yield repository + ":guide", repository + ":"
    finally:
        subprocess.run(["docker", "rmi", repository + ":guide", repository + ":guide-runtime", released], capture_output=True)
        for by_digest in docker("image", "ls", "--digests", "--format", "{{.Repository}}@{{.Digest}}", repository).split():
            subprocess.run(["docker", "rmi", by_digest], capture_output=True)  # the services pull it so
        subprocess.run(["docker", "rm", "--force", registry], capture_output=True)


@contextlib.contextmanager
def site(root, repository, work):
    """The address of the short line on a copy of the site: /install as docs/guide/build writes it, with the images of the
    run in the place of those of the release."""
    folder = work / "site"
    folder.mkdir()
    script = (root / "deploy/install.sh").read_text(encoding="utf-8")
    (folder / "install").write_text(script.replace("ghcr.io/bigbrotr/bigbrotr", repository), encoding="utf-8")

    class Handler(http.server.SimpleHTTPRequestHandler):
        def __init__(self, *args):
            super().__init__(*args, directory=folder)

        def log_message(self, *args):
            pass

    with http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        threading.Thread(target=server.serve_forever, daemon=True).start()
        yield "http://127.0.0.1:%d/install" % server.server_port
        server.shutdown()


def contents(folder):
    """What init made in a folder: each path with its mode, and what is in a file; of a secret its length, and "?" for OWN."""
    out = {}
    for path in sorted(folder.rglob("*")):
        name, holds = path.relative_to(folder).as_posix(), None
        if path.is_file():
            holds = len(path.read_bytes()) if name.startswith("secrets/") else OWN.sub("?", path.read_text(encoding="utf-8"))
        out[name] = (oct(path.lstat().st_mode), holds)
    return out


def same_folder(one, other):
    """The error when init made two different folders, else None."""
    one, other = contents(one), contents(other)
    differ = sorted(name for name in one.keys() | other.keys() if one.get(name) != other.get(name))
    return "the short line and the long one make different folders: %s" % ", ".join(differ) if differ or not one else None


class Receiver:
    """What notify_url and heartbeat_url name in a session: a listener that containers reach, and what it got."""

    def __enter__(self):
        got = self.got = []

        class Handler(http.server.BaseHTTPRequestHandler):
            def answer(self):
                body = self.rfile.read(int(self.headers.get("Content-Length") or 0))
                got.append((self.path, body))
                self.send_response(200)
                self.send_header("Content-Length", "0")
                self.end_headers()

            do_GET = do_POST = do_HEAD = answer

            def log_message(self, *args):
                pass

        gateway = docker("network", "inspect", "bridge", "--format", "{{(index .IPAM.Config 0).Gateway}}")
        self.server = http.server.ThreadingHTTPServer((gateway, 0), Handler)
        self.url = "http://%s:%d" % self.server.server_address
        threading.Thread(target=self.server.serve_forever, daemon=True).start()
        return self

    def __exit__(self, *_):
        self.server.shutdown()
        self.server.server_close()

    def errors(self):
        """notify test posts a line for a person in `text`, and asks the heartbeat URL once."""
        posts = [json.loads(body) for path, body in self.got if path == "/notify_url"]
        lines = [p.get("text") for p in posts if p.get("type") == "test"]
        out = []
        if not lines or not all(lines):
            out.append("notify test: no post of the type test with a text at notify_url: %r" % posts)
        if not any(path == "/heartbeat_url" for path, _ in self.got):
            out.append("notify test: no request at heartbeat_url")
        return out


@contextlib.contextmanager
def engine_images(own, release, work):
    """The environment in which Compose runs the engines under image names of this run, and the call that gives them
    these names: the page of the removal takes the images of the installation away, and other projects of this host use
    the engines by the names that they have there. The proxy has a port of its own on 127.0.0.1 in the place of 80 and 443,
    and curl finds the public name there."""
    config = docker("compose", "-f", str(release), "--profile", "proxy", "config", "--no-interpolate", "--format", "json")
    pinned = {name: service["image"] for name, service in json.loads(config)["services"].items()
              if not service["image"].startswith(own)}
    names = {service: "guide-%d/%s:run" % (os.getpid(), service) for service in pinned}
    with socket.create_server(("127.0.0.1", 0)) as free:
        port = free.getsockname()[1]
    services = {service: {"image": name} for service, name in names.items()}
    services["proxy"]["ports"] = "@ports@"
    override = work / "images.yaml"
    override.write_text(json.dumps({"services": services}).replace(
        '"@ports@"', '!override ["127.0.0.1:%d:443"]' % port), encoding="utf-8")
    (work / ".curlrc").write_text(
        'connect-to = "%s:443:127.0.0.1:%d"\ncacert = "%s/run-install/bigbrotr/data/caddy/caddy/pki/authorities/local/root.crt"\n'
        % (DOMAIN, port, work), encoding="utf-8")

    def tag():
        for service, image in pinned.items():
            if subprocess.run(["docker", "image", "inspect", image], capture_output=True).returncode != 0:
                docker("pull", "--quiet", image)
            docker("tag", image, names[service])

    try:
        yield {"COMPOSE_FILE": "compose.yaml:deploy/compose.yaml:%s" % override, "CURL_HOME": str(work)}, tag
    finally:
        subprocess.run(["docker", "rmi", *names.values()], capture_output=True)


def guarded(line, own):
    """The line of a page, behind a look at what it takes: a line that removes images ends the session when one of them
    has no name of this run. `bash -e` goes on after `a && b` when `a` fails, so such a line gets an end of its own."""
    if line in ("./bigbrotr status", "./bigbrotr open"):
        # Until collect has given its first tick, and serve listens, some seconds after `up -d`, there is no answer: the
        # page says to type it again. The line itself is typed last, so its error ends the session.
        return ["for _ in {1..60}; do %s > /dev/null 2>&1 && break; sleep 1; done" % line, line]
    if line.endswith("/install | sh"):
        return [line, 'cp -a bigbrotr "$PWD.made"']  # before the next lines change it
    if "--rmi" not in line:
        return [line + " || exit" if "&&" in line else line]
    return ["if docker compose config --images | grep -Ev '^(guide-%d/|%s)'; then" % (os.getpid(), re.escape(own)),
            "  echo 'the image above is not of this run: nothing was removed'; exit 1", "fi", line]


def swapped(command, values):
    """The command with the values of this run in the place of those that stand on a page for the reader's own."""
    command = guide.IMAGE.sub(values["image"], command).replace(SCRIPT, values["script"])
    # The build of the image from the source: the tree of this run in the place of a download, and in the place of the
    # compilation the image of the run, which the same `docker build` made.
    command = command.replace("https://github.com/BigBrotr/bigbrotr", values["tree"])
    if command.endswith("/deploy/build-image"):
        command += " %s %s" % (values["runtime"], values["image"])
    if "BIGBROTR_DOMAIN=" in command:
        command += "; mkdir -p local/caddy; echo 'tls internal' > local/caddy/tls.caddy"
    return command.replace("/mnt/big", values["big"]).replace("/mnt/usb", values["usb"]).replace("/mnt/stick", values["usb"])


def play(blocks, folder, env, receiver, own, document=None):
    """Runs the blocks, each a ("page:line", lines), in one shell on a terminal; gives the error of the session or
    None. Each answer of the API has to fit `document`, the OpenAPI document of the version that runs."""
    script = [ASK]
    kept = folder.with_suffix(".answers")
    kept.mkdir()
    examples = []
    for i, (where, lines) in enumerate(blocks):
        script.append("printf '%s%d%s\\n'" % (MARK, i, MARK))
        for line in lines:
            if answers.CURL.match(line):
                file = kept / str(len(examples))
                examples.append((where, line, file))
                ask = "ask %s '%s' %s" % (shlex.quote(str(file)), " ".join(answers.statuses(line)), line)
                script.append(ask + " || exit" if "&&" in line else ask)
            elif answers.asked(line):
                return "%s: the answer goes into a pipe, where nothing holds it against openapi.json: %s" % (where, line)
            else:
                script += guarded(line, own)
    file = folder.with_suffix(".sh")
    file.write_text("\n".join(script) + "\n", encoding="utf-8")
    pid, terminal = pty.fork()
    if pid == 0:
        os.chdir(folder)
        os.execvpe("bash", ["bash", "-e", "-o", "pipefail", str(file)], env)
    said, block, replies, end = "", -1, list(ANSWERS), time.monotonic() + SESSION_TIMEOUT
    began = []  # when each block began
    asked = 0  # what is said before it has its answer
    while time.monotonic() < end:
        if not select.select([terminal], [], [], 1)[0]:
            continue
        try:
            data = os.read(terminal, 65536)
        except OSError:  # the shell has ended
            break
        if not data:
            break
        said += data.decode("utf-8", "replace")
        here = said.count(MARK) // 2 - 1
        if here > block:
            block = here
            began += [time.monotonic()] * (block + 1 - len(began))
            pasted = PASTED.search("\n".join(blocks[block][1]))
            if pasted:
                os.write(terminal, ("%s/%s\n\x04" % (receiver.url, Path(pasted.group(1)).name)).encode())
        new = said[asked:]
        if CONFIRM.search(new):
            asked = len(said)
            os.write(terminal, (BACKUP.findall(new)[-1] + "\n").encode())
        elif ASKS.search("\n".join(blocks[max(block, 0)][1])) and replies and PROMPT.search(new):
            asked = len(said)
            os.write(terminal, (replies.pop(0) + "\n").encode())
    timed_out = time.monotonic() >= end
    with contextlib.suppress(ProcessLookupError):
        os.killpg(pid, signal.SIGKILL if timed_out else signal.SIGHUP)  # nothing when the shell has ended by itself
    code = os.waitstatus_to_exitcode(os.waitpid(pid, 0)[1])
    if os.environ.get("GUIDE_SESSION_LOG"):
        began.append(time.monotonic())
        with open(os.environ["GUIDE_SESSION_LOG"], "a", encoding="utf-8") as log:
            for i, (part, (where, lines)) in enumerate(zip(said.split(MARK)[2::2], blocks)):
                log.write("== %s (%d s)\n%s\n--\n%s\n" % (where, began[i + 1] - began[i], "\n".join(lines),
                                                         part.replace("\r\n", "\n").strip()))
    if timed_out:
        return "%s: no end after %d s: %s" % (blocks[max(block, 0)][0], SESSION_TIMEOUT, said.split(MARK)[-1][-2000:])
    if code != 0:
        return "%s: the block exited %d: %s" % (blocks[max(block, 0)][0], code, said.split(MARK)[-1].strip()[-2000:])
    wrong = []
    for where, line, file in examples:
        address = answers.asked(line)
        if address:
            status = file.with_suffix(".status").read_text(encoding="utf-8")
            wrong += ["%s: the answer of %s %s does not fit openapi.json: %s" % (where, *address, reason)
                      for reason in answers.errors(document, *address, status, file.read_text(encoding="utf-8"))]
    return "\n".join(wrong) or None


def run(commands, image, root):
    """Runs every session of the guide; commands: (name, "page:line", command) in order. Gives the errors."""
    if not commands:
        return []
    errors = []
    document = json.loads(docker("run", "--rm", image, "schema", "openapi"))
    # The backup folder is on another disk than the data, and each host has /dev/shm. A container has its own one, so
    # `config check` of a session calls that folder missing.
    with tempfile.TemporaryDirectory(prefix="guide-session-") as work, \
            tempfile.TemporaryDirectory(prefix="guide-session-", dir="/dev/shm") as usb, \
            Receiver() as receiver:
        work = Path(work)
        with release_image(image, root, work) as (own, repository), \
                engine_images(repository, work / "release/compose.yaml", work) as (files, tag), \
                site(root, repository.removesuffix(":"), work) as script:
            values = {"image": own, "big": str(work / "big"), "usb": usb, "tree": str(root), "runtime": image, "script": script}
            (work / "big").mkdir()  # else `sudo install -d` of a page makes it for root, and no cleanup can remove it
            for name in dict.fromkeys(name for name, _, _ in commands):
                # The session that builds the image runs its own one.
                values["image"] = "guide-%d/bigbrotr:built" % os.getpid() if name == "run:source" else own
                blocks = {}
                for of, where, command in commands:
                    if of == name:
                        blocks.setdefault(where, []).append(swapped(command, values))
                folder = work / name.replace(":", "-")
                folder.mkdir()
                project = "guide-%d-%s" % (os.getpid(), name.partition(":")[2])
                env = {k: os.environ[k] for k in ("HOME", "PATH", "USER") if k in os.environ}
                env.update(LANG="C.UTF-8", TERM="xterm", NO_COLOR="1", COMPOSE_PROGRESS="plain",
                           COMPOSE_PROJECT_NAME=project, **files)
                tag()  # the session before took the names away
                before = tags_of(image)
                try:
                    error = play(list(blocks.items()), folder, env, receiver, repository, document)
                finally:
                    # The container of a command that was cut is none of a service, so `down` leaves it.
                    of_project = "label=com.docker.compose.project=" + project
                    cut = docker("ps", "--quiet", "--filter", of_project, "--filter", "label=com.docker.compose.oneoff=True")
                    if cut:
                        subprocess.run(["docker", "rm", "--force", *cut.split()], capture_output=True)
                    subprocess.run(["docker", "compose", "-p", project, "down", "--volumes", "--remove-orphans"],
                                   capture_output=True, cwd=work)
                    if name == "run:source":  # the names that deploy/build-image gave
                        subprocess.run(["docker", "rmi", values["image"], *(tags_of(image) - before)], capture_output=True)
                made = work / "run-install.made"
                if name == "run:hand" and not error and made.is_dir():
                    error = same_folder(made, folder / "bigbrotr")
                if error:
                    errors.append(error)
        if not errors and any("notify test" in command for _, _, command in commands):
            errors = receiver.errors()
    return errors
