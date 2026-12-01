# Builder image pin

`reference` names the builder image the native build compiles controllers in,
by digest. `aps deploy` writes it into the build profile it generates when no
`--profile` is given, and `scripts/reactor_fixture.sh` uses it for the fixture
build. The build never pulls: pull the image into podman or Docker first, for
example `podman pull "$(cat scripts/builder-image/reference)"`.
