# macOS app artifact for real-Mac testing

`.github/workflows/build-mac-phase-app.yml` builds the desktop app on a GitHub-hosted Apple Silicon (`macos-15`) runner from the pushed commit (or, by manual dispatch, a chosen branch, tag or commit). It uses no repository secrets and no Apple signing identity or certificate. The app is **ad-hoc signed for local testing only**: it is not Developer ID signed and not notarized.

The workflow builds the `batonly` command-line program and includes it in `Batonly.app/Contents/MacOS/batonly`, as the release app does, so setup and sharing can work on a fresh Mac without another install. It zips the `.app` with `ditto`, which preserves executable bits and symlinks, and uploads the zip with `SHA256SUMS` and `BUILDINFO.txt`.

## Run it

GitHub only accepts `workflow_dispatch` for a workflow whose file is on the default branch. Until this workflow is on the default branch, trigger it with a push to a temporary `mac-build/**` branch at the commit you want to build. For example, to build the phase branch head once this workflow is merged there:

```sh
git fetch origin feature/phase3-claude-code-mac
git push origin origin/feature/phase3-claude-code-mac:refs/heads/mac-build/phase3-app
```

The push starts the build and checks out that pushed commit. When the run finishes, delete the temporary branch:

```sh
git push origin --delete mac-build/phase3-app
```

If the workflow file is on the default branch, this also works:

```sh
gh workflow run build-mac-phase-app.yml --repo rehatch-ai/batonly-public --ref feature/phase3-claude-code-mac
gh workflow run build-mac-phase-app.yml --repo rehatch-ai/batonly-public --ref feature/phase3-claude-code-mac -f ref=<branch|tag|commit>
```

The run log and the run summary print the commit, artifact name, file size and SHA-256. The artifact name and `BUILDINFO.txt` carry the full 40-character commit SHA.

## Download and run on the Mac

No repository secrets are needed. Use `gh` signed in as any GitHub account that can read the repository, or download the artifact from the workflow run page:

```sh
gh run list --repo rehatch-ai/batonly-public --workflow build-mac-phase-app.yml --limit 5
gh run view <run-id> --repo rehatch-ai/batonly-public
gh run download <run-id> --repo rehatch-ai/batonly-public \
  --name batonly-mac-arm64-app-<40-char-commit-sha> --dir mac-app
cd mac-app
shasum -a 256 -c SHA256SUMS
ditto -x -k Batonly-mac-arm64.zip .
open Batonly.app
```

The artifact is arm64 (Apple Silicon) and needs macOS 13 or later. It is for local testing, not distribution. Because it is ad hoc signed and not notarized, Gatekeeper does not treat it like a release build; if a transfer adds the quarantine attribute, clear it on the test copy with `xattr -dr com.apple.quarantine Batonly.app` before opening.
