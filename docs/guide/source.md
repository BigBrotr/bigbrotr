# Build it from the source

There is no release yet, so no image of BigBrotr is there to download. This page builds the image on your machine and gives
it the name of the first release, `ghcr.io/bigbrotr/bigbrotr:0.1.0`. From then on every command of these documents works as
it is written.

You need `git`, Docker 27 or newer, and about 5 GB of disk for the build. Docker does all of it, with no Rust on your
machine:

<!-- test: run:source -->
```sh
git clone https://github.com/BigBrotr/bigbrotr source
source/deploy/build-image
```

The build takes some minutes on a fast machine, and up to an hour on a small one. This is the proof that the image is there:

<!-- test: run:source -->
```sh
docker run --rm ghcr.io/bigbrotr/bigbrotr:0.1.0 --version
```

It prints the version, `0.1.0+`, with the first digits of the commit that you built. Go on with [Try it small](try.md) or
[Install](install.md), in another folder than `source`.

**A newer build:** `git -C source pull`, then `source/deploy/build-image` again. Until `1.0.0` a newer build can need new
databases, so an installation is for trying it.
