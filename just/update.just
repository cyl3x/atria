# What is generated or kept from elsewhere: `just update` rewrites the generated files.

set working-directory := '..'

# the generated files: services' library files, reference pages, the crate diagram
[default]
reference:
    tools/update-reference.sh

# the vendored crates: refresh (after a pull or in a new worktree), edit, export, upgrade, …
vendor *args='refresh':
    tools/vendor.sh {{ args }}

# an example's README stills and video, from its flow file
media example out *args:
    cargo run -q -p atria-e2e --example media -- {{ example }} {{ out }} {{ args }}
