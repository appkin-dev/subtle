TinyASR is the Rust source from [17d480f](https://github.com/dkaraush/tinyasr/tree/17d480f8b9fba8cce6e46d91e4c66a339df0e00a), Apache-2.0.
crates.io has this model format only from 0.2.0 on, released after this commit.
Keeping the library here avoids fetching the upstream model collection during a build.
The Rust source is unchanged apart from trailing whitespace. The manifest builds the Rust library alone and uses Subtle's profiles.
