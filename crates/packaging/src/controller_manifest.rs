// Keep the controller package and dependency declaration identical in
// the CLI build, portable artifacts and native builds.
macro_rules! controller_manifest {
    ($membership:literal, $runtime:literal) => {
        concat!(
            "[package]\nname = \"controller\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n",
            "[workspace]\n",
            $membership,
            "\n[dependencies]\nruntime = { path = \"",
            $runtime,
            "\" }\n",
        )
    };
}
