# Settings and helpers

| Item | What |
|---|---|
| `Settings` | namespace, instance label, worker, run container, exec client, readiness time, `idle`, `reap_every`, `client_env`, the image prefixes a repository may name (`RUN_POD_REPOSITORY_IMAGES`, empty: none) and the `workspace` image pinned by digest (`RUN_POD_WORKSPACE_IMAGE`). `Settings::new(namespace, instance, worker)` has defaults |
| `Invocation` | the command line of `adam-kube-exec`: `to_args()`, `parse(args)`, `remote_argv()`; `Mode::{Run, Shell}` |
| `names` | `pod_name(prefix, run)` is `<prefix>-<12 hex of sha256(run id)>`, with the prefix `adam-run` unless `RUN_POD_NAME_PREFIX` (`Settings::pod_name_prefix`) names another; `is_pod_name_prefix`; `selector(instance)`; the label and annotation keys |
| `install_crypto_provider()` | names aws-lc-rs as rustls' default, since the coder's tree also enables `ring` and rustls panics rather than guess. `connect` and `adam-kube-exec` call it; call it first if you build your own `kube::Client`. Idempotent |
| `exec` | what `pods/exec` gives: `stream(..)`, `exit_status(&Status)`, `stdin_is_null()` |

A session's `image_digest()` is the `sha256:` digest from the container status's `imageID`, or `None`; never guessed.
