# robtic-rrl: Robtic Rules 2

The plugin language for Robtic's bots. Source files use the `.rrl` extension; shared plugins travel as `.robtic`
files (kind `discord.plugin`). The language reference is `Documents/robtic_rules.md`.

```
source ──► lexer.rs ──► parser.rs ──► ast.rs ──► check.rs ──► errors, warnings, permissions
```

```sh
cargo run -p robtic-rrl -- check crates/rrl/examples/streaks.rrl
cargo run -p robtic-rrl -- permissions crates/rrl/examples/streaks.rrl
cargo run -p robtic-rrl -- ast crates/rrl/examples/boosts.rrl
cargo test -p robtic-rrl
```

Built: lexer, parser, checker and the CLI. Next: the evaluator and test runner, the engine wiring (events, storage,
timers, commands), and a WASM build for the dashboard editor.
