# What the repository keeps by hand next to a source of truth, and no build is needed to check (docs/testing.md, "What CI enforces").
{ pkgs, self }:
pkgs.runCommand "atria-repo-check"
  {
    nativeBuildInputs = with pkgs; [ shellcheck python3 git patch diffutils cargo-machete just ];
    src = self;
  }
  ''
    cd $src
    failed=0
    step() {
      echo "== $1"
      shift
      "$@" || { echo "failed: $* (docs/testing.md, \"What CI enforces\")" >&2; failed=1; }
    }

    step "shell scripts" shellcheck --shell=bash tools/*.sh
    step "contrib's scripts" shellcheck --shell=sh contrib/gnupg/pinentry-atria-fallback contrib/greeter/atria-greeter contrib/greeter/atria-greeter-in-compositor
    # the justfile is how developers find the commands: it parses, and every tool it calls exists
    justfile_tools() {
      just --justfile justfile --list --list-submodules >/dev/null || return 1
      for tool in $(grep -oh 'tools/[A-Za-z0-9_./-]*' justfile just/*.just | sort -u); do
        [ -e "$tool" ] || { echo "the justfile calls $tool, which does not exist" >&2; return 1; }
      done
    }
    step "the justfile parses and calls tools that exist" justfile_tools
    # NixOS generates its own PAM stacks (checks.modules holds them to the same rules), so the files are compared with the rules, not with a module
    pam_check() {
      local file
      for file in contrib/pam/atria-lock*; do
        # a stack ends in a refusal, so that only a module that accepts unlocks
        test "$(grep '^auth' "$file" | tail -n 1 | tr -s ' ')" = "auth required pam_deny.so" || { echo "$file does not end its auth stack in pam_deny" >&2; return 1; }
      done
      # the typed method's stack is self-contained: no include of the distribution's, which holds every factor it has
      if grep -q -E '^[a-z]+\s+(include|substack)' contrib/pam/atria-lock*; then echo "a PAM file in contrib includes another stack" >&2; return 1; fi
      # a passive method has no pam_faillock (a conversation nobody is at would count toward locking the password out) and no pam_unix
      for file in contrib/pam/atria-lock-*; do
        if grep -v '^#' "$file" | grep -q -E 'pam_faillock|pam_unix'; then echo "$file is passive and holds pam_faillock or pam_unix" >&2; return 1; fi
      done
      test "$(grep -v '^#' contrib/pam/atria-lock | tr -s ' ')" = "$(printf 'auth sufficient pam_unix.so\nauth required pam_deny.so\naccount required pam_permit.so')"
    }
    step "the lock's PAM files in contrib end in pam_deny, the passive ones hold no pam_faillock" pam_check
    if [ -f tools/check-docs.py ]; then
      step "links and named paths in the Markdown outside the guide" python3 -I tools/check-docs.py
    fi
    if [ -f tools/test-check-docs.py ]; then
      step "the Markdown check finds a broken link in a tracked file" python3 -I tools/test-check-docs.py
    fi
    step "end-to-end tests are in the e2e check" python3 -I tools/check-e2e-tests.py
    # the crates only: the vendored manifests keep upstream's unused dependencies
    step "unused dependencies" cargo-machete crates examples

    test $failed = 0
    touch $out
  ''
