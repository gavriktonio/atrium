# Email eval set

Invented emails for the email classifier (ADR 0033), scored by
`cargo run -p atrium-ai --bin email-eval`. No real mail: names, projects
and addresses come from `../registry.yaml`, open tasks from `tasks.yaml`.

Each case gives the email and what should happen: whether it needs the
recipient (`actionable`), the labels that count as right (`leaf`), and
for actionable mail how many items and of which kinds. A case can give
`lessons`: what the user said about earlier emails (ADR 0034), as the
models would read them.
