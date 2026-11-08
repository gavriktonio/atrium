# Prompt templates

Each job's prompts live in `<job>/<version>/` as `system.md` and `user.md`;
the template id is `<job>/<version>`, e.g. `guess_task_properties/v1`.
`{{name}}` placeholders are filled by the job in Rust (`src/prompts.rs`).

Never edit a version that has shipped: copy it to `v2`, point the job at the
new id, and run `cargo run -p lifehub-ai --bin ai-eval` on both to compare.
