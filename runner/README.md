# Launchbay Runner

The build Mac's own small app: it sets the Mac up to take builds from a shared queue (the
background service, joining, a checklist of what each app needs, importing an app's signing keys)
and then shows what it's doing: the build it's running with its log, what's next for it, its
recent builds, and a switch to pause. It talks only to the Mac's own Launchbay daemon, which it
carries (`bin/launchbay`, from `../target/release`).

```bash
bun install
bun run package     # cargo build --release, then build/release/Launchbay Runner.app
```

Basalt builds for the machine it runs on, so an Intel build needs an Intel Mac: the
`runner-intel.yml` workflow builds one on GitHub's Intel macOS runners and uploads it as
`Launchbay-Runner-x86_64.zip`.
