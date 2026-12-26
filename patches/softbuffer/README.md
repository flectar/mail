`0042-dependency-scanner.patch` lists eight dependencies that `cargo machete`
can't see used: `wayland-backend` and `wayland-sys`, which only the features
name, and six for tests and examples that the published archive leaves out.

