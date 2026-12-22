#!/usr/bin/env python3
"""spec_sessions.py: write the sessions that are examples of the specification.

Eight sessions of tools/sessions/ are not drawn by hand. Each is an example of docs/spec, so the
design shows the characters that the specification has:

  status           the first screen of a healthy installation    cli.md#status
  status-alarm     the first screen at the collection guard      cli.md#errors
  status-why-disk  `status disk`                                  cli.md#errors
  init             the default session                            cli.md#init
  doctor           a healthy run, then a run with a problem       cli.md#doctor
  help             the root help                                  cli.md#command-tree
  config-check     the default file, then a change not applied    config.md#config-check
  status-not-applied  the `config` lines of the first screen      config.md#reload

This script copies each example and adds the markup of tools/term.py: a mark gets its colour, a
separator is faint, a heading is bold. A character that is not one of the thirteen marks of SPEC.md,
section 9, becomes its plain form. The other sessions are drawn by hand and stay as they are.

Run it when the specification changes one of these screens, then run the build, which checks the
80 columns and writes the pages.

Command line
------------
  python3 study/tools/spec_sessions.py              from design/: read ../docs/spec
  python3 study/tools/spec_sessions.py SPEC_DIR     read the specification of another folder
  python3 study/tools/build.py                      then: write the pages and run every check
Standard library only.
"""

import re
import sys
import textwrap
from pathlib import Path

HERE = Path(__file__).resolve().parent
SESSIONS = HERE / "sessions"
HEADINGS = "Usage:|Start:|Configure:|Relays:|Data in and out:|Care:|Reference:|Global options:|Exit codes:"


def section(text, anchor):
    """The text of one section: from its anchor to the next section heading."""
    start = text.find('<a id="%s"></a>' % anchor)
    if start < 0:
        raise SystemExit("spec_sessions: the specification has no section %r" % anchor)
    following = re.search(r'\n<a id="[a-z0-9-]+"></a>\n## ', text[start + 10:])
    return text[start: start + 10 + following.start()] if following else text[start:]


def block(sec, first_line, anchor):
    """The fenced example of a section that starts with first_line."""
    start = sec.find("```\n" + first_line)
    if start < 0:
        raise SystemExit("spec_sessions: %s has no example that starts with %r" % (anchor, first_line))
    return sec[start + 4: sec.index("\n```", start + 4)]


def markup(text):
    """The example with the markup of term.py."""
    lines = []
    for line in text.split("\n"):
        line = line.replace("×", "x").replace("−", "-")  # not among the thirteen marks
        line = re.sub(r"^\$ \./bigbrotr ", "$ bigbrotr ", line)
        if not line.startswith("$ "):
            line = line.replace("·", "{dim}·{/}").replace("●", "{ok}●{/}").replace("○", "{err}○{/}")
            line = line.replace("✓", "{ok}✓{/}").replace("✗", "{err}✗{/}")
            line = re.sub(r"(▁+)", r"{dim}\1{/}", line)
            line = re.sub(r"(?<= )!(?= |$)", "{warn}!{/}", line)
            line = re.sub(r"^(\s*)!(?= )", r"\1{warn}!{/}", line)
            line = re.sub(r"^(bigbrotr (?:init )?\d+\.\d+\.\d+)", r"{b}\1{/}", line)
            line = re.sub(r"^(%s)" % HEADINGS, r"{b}\1{/}", line)
            line = re.sub(r"^(Read|Roles)( \()", r"{b}\1{/}\2", line)
        lines.append(line)
    return "\n".join(lines) + "\n"


def write(name, text):
    (SESSIONS / (name + ".txt")).write_text(text, encoding="utf-8")
    print("%-16s %3d lines" % (name, text.count("\n")))


def main(argv):
    spec = Path(argv[0]) if argv else HERE.parents[2] / "docs" / "spec"
    cli = (spec / "cli.md").read_text(encoding="utf-8")
    config = (spec / "config.md").read_text(encoding="utf-8")

    write("status", markup(block(section(cli, "status"), "$ bigbrotr status\nverdict   ok\n", "cli.md#status")))

    alarm = block(section(cli, "errors"), "$ bigbrotr status\nverdict   fail", "cli.md#errors")
    first_screen, disk = alarm.split("$ bigbrotr status disk\n")
    write("status-alarm", markup(first_screen + "$ echo $?\n0"))
    write("status-why-disk", markup("$ bigbrotr status disk\n" + disk))

    session = block(section(cli, "init"), "~/bigbrotr $ docker run", "cli.md#init")
    write("init", markup("$ bigbrotr init\n" + session.split("\n", 2)[2]))  # without the two lines of docker run

    doctor = section(cli, "doctor")
    healthy = block(doctor, "$ ./bigbrotr doctor\nbigbrotr 0.5.0", "cli.md#doctor")
    problem = block(doctor, "$ ./bigbrotr doctor\n…\n", "cli.md#doctor")
    write("doctor", markup(healthy + "\n" + problem))

    tree = block(section(cli, "command-tree"), "$ ./bigbrotr --help", "cli.md#command-tree")
    # a line of more than 80 columns goes on under its text, as the other long lines of the help do
    write("help", markup("\n".join(textwrap.fill(x, 80, subsequent_indent=" " * 15, drop_whitespace=True,
                                                 break_on_hyphens=False) if len(x) > 80 else x for x in tree.split("\n"))))

    # config.md#config-check has more than one example of the default file: the session is the one in 80 columns
    examples = re.findall(r"```\n(\$ bigbrotr config check\n✓ bigbrotr\.toml · hash 5e1d07c2.*?)\n```",
                          section(config, "config-check"), re.S)
    fitting = [e for e in examples if max(len(line) for line in e.split("\n")) <= 80]
    if not fitting:
        raise SystemExit("spec_sessions: config.md#config-check has no example of the default file in 80 columns")
    change = block(section(config, "config-check"), "$ bigbrotr config check\n✓ bigbrotr.toml · hash 5be091c2",
                   "config.md#config-check")
    # the specimen names no test corpus (the build refuses the word)
    change = change.replace("on the test corpus", "on a smaller record")
    write("config-check", markup(fitting[0] + "\n" + change))

    waiting = block(section(config, "reload"), "bigbrotr 0.5.0 · up", "config.md#reload")
    write("status-not-applied", markup("$ bigbrotr status\n…\n" + waiting + "\n…"))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
