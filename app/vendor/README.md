TinyASR is the Rust source from [39021c5](https://github.com/dkaraush/tinyasr/tree/39021c5372df3d311c9968583c60331e03ab097b), GPL-3.0-or-later.
The crates.io release predates vocabulary support and the current model format.
Keeping the library here avoids fetching the upstream model collection during a build.
The Rust source is unchanged apart from trailing whitespace. The manifest builds the Rust library alone and uses Subtle's profiles.
