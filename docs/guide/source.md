# Build it from the source

There is no release yet, so no image of BigBrotr is there to download. This page builds the image on your machine and gives
it the name of the first release, `ghcr.io/bigbrotr/bigbrotr:0.1.0`. From then on every command of these documents works as
it is written, but one: the short line of [Install](install.md) needs the release, and that page says what to type.

You need `git`, Docker 27 or newer, and about 3 GB of disk for the build (estimate). Docker does all of it, with no Rust on your
machine:

<!-- test: run:source -->
```sh
git clone https://github.com/BigBrotr/bigbrotr source
source/deploy/build-image
```

The build took 24 minutes on a machine with 28 cores that was busy with other work; on a small machine count on an hour
(estimate). This is the proof that the image is there:

<!-- test: run:source -->
```sh
docker run --rm ghcr.io/bigbrotr/bigbrotr:0.1.0 --version
```

It prints the version, `0.1.0+`, with the first digits of the commit that you built. Go on with [Try it small](try.md) or
[Install](install.md), in another folder than `source`.

**A newer build:** `git -C source pull`, then `source/deploy/build-image` again. Until `1.0.0` a newer build can need new
databases, so an installation is for trying it.

**After a removal:** the removal of an installation [with its images](remove.md) takes the image of this build too, and no
registry has another one. Run `source/deploy/build-image` again before the next installation: this is quick while Docker
still has the parts of the build.
