# Phosmachina — website

The real site: 3-crate Rust workspace (phos-core, phos-content, phos-web).
Spec: `../docs/superpowers/specs/2026-08-16-phosmachina-redesign.md`

## Dev loop (host)

```bash
cp .env.example .env   # first clone only
just dev-infra     # postgres (+ kroki with --profile diagrams)
just dev-rust      # cargo run -p phos-web
just dev-rust-watch  # bacon; cargo install bacon --locked
just check && just test
just db-reset / just test-integration  # DB-backed tests
```
