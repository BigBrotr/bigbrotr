# Privacy

<!-- summary: What this site and the program know about you: the site has no cookie and no script, and the program tells the project nothing. -->

## This site

These pages set no cookie, run no script, have nothing to fill in, and load nothing from another host. The project does not
count its visitors.

The pages lie on GitHub Pages. GitHub keeps the address (IP) of each visitor for its own security, and
[says so](https://docs.github.com/en/pages/getting-started-with-github-pages/what-is-github-pages#data-collection). The
project does not get these addresses.

## The program

BigBrotr sends nothing to the project: there is no telemetry and no account, and it asks GitHub for a newer version only when
you type `bigbrotr upgrade`. An installation connects to relays, to the DNS server of its host, which learns their names, and
to what its user turns on, such as messages or a backup at another place. What each connection sends is in
[one list](https://github.com/BigBrotr/bigbrotr/blob/dev/docs/spec/security.md#outbound).

The data of an installation is on the machine of the person who runs it, and that person answers for it. The project runs one
installation of its own, for tests. The project has no way into the others: it can change or delete nothing there, and it can
read only what their user opens to everybody. What a relay sees of an installation is on the page
[for relay operators](../operators/index.html).

## Your events

An installation keeps public events, and which relays had them. Of a private message it keeps no content, unless its user
chose to. The rest of it stays, as the relays have it: the key that signed it, its time, and the key that it is for.

When you ask the relays to delete an event, an installation that receives your request keeps the event, and marks it as one
that its author asked to delete. To have something removed, write to the person who runs the installation, and for
the one of the project [to the project](../index.html#project).
