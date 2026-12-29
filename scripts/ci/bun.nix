# Bun 1.5.0, the version in package.json, which the pinned nixpkgs does not have yet.
# Its own recipe for another release, so the binary also runs on a machine without
# the usual dynamic loader. The hash is for bun-linux-x64-baseline.zip.
let
	nixpkgs = fetchTree {
		type = "github";
		owner = "NixOS";
		repo = "nixpkgs";
		rev = "02c087f3fe673c9e317f206a627cb6b910336dbe";
		narHash = "sha256-IoNisKcGbUjdd45qCqywGMCYmZ5EnkxezvLII0FWwNA=";
	};
	pkgs = import nixpkgs { system = "x86_64-linux"; };
	version = "1.5.0";
in
pkgs.bun.overrideAttrs {
	inherit version;
	src = pkgs.fetchurl {
		url = "https://github.com/oven-sh/bun/releases/download/bun-v${version}/bun-linux-x64-baseline.zip";
		hash = "sha256-leV+7L4V1FcLA1O60Onu4zZWyKTlM67oZ3ga2+LacB0=";
	};
}
