# The Linux CI runner (docs/ci.md): GitHub's runner image (Ubuntu 24.04) plus
# what GitHub's hosted Ubuntu image has and the workflows use. Built and
# started by ../setup-linux.sh.
FROM ghcr.io/actions/actions-runner:2.338.2

# qemu-user-static runs the x86_64 release binaries for release.yml's checks.
RUN sudo apt-get update \
    && sudo apt-get install -y --no-install-recommends \
        build-essential ca-certificates curl file git jq pkg-config python3 \
        qemu-user-static shellcheck unzip xz-utils zstd \
    && sudo rm -rf /var/lib/apt/lists/*

# Everything a job leaves behind for the next one lives in one volume:
# the runner's registration, its work dir and tool cache, Rust and the
# cargo target dir (shared by the jobs on this runner, see job-started.sh).
ENV PERSIST=/home/runner/persist
ENV CARGO_HOME=$PERSIST/cargo \
    RUSTUP_HOME=$PERSIST/rustup \
    CARGO_TARGET_DIR=$PERSIST/target \
    ACTIONS_RUNNER_HOOK_JOB_STARTED=/home/runner/job-started.sh
ENV PATH=$CARGO_HOME/bin:$PATH
RUN mkdir -p "$PERSIST"

COPY --chown=runner:runner linux/entrypoint.sh job-started.sh /home/runner/
ENTRYPOINT ["/home/runner/entrypoint.sh"]
