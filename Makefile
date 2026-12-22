# Neo4j virtual schema: every gate, runnable locally exactly as CI runs it (docs/development.md).
#   make quality        all PR gates that need no database (lint-workflows … fuzz-replay)
#                       lint-types needs pyexasol: PYTHON=<the starter kit's pyexasol interpreter> locally
#   make mutants-diff BASE=origin/main   mutation testing of the lines changed since BASE;  make mutants: all
#   make coverage       instrumented tests + ratchet;  make coverage-update raises the floors
#   make build-so verify-so ARCH=x86_64|aarch64   release library in the toolchain image + checks
#   make neo4j-it NEO4J_TEST_URI=bolt://127.0.0.1:7687 NEO4J_TEST_PASSWORD=…   driver integration
#   make e2e ARCH=…     install the built library into Exasol (starter kit) and smoke-test it
#   make e2e-graph e2e-diff e2e-catalogue e2e-perf e2e-bug001   the end-to-end suites on the e2e graphs
SHELL := bash
.SHELLFLAGS := -euo pipefail -c
# Coverage exclusions and fuzzing need nightly; release builds use rust-toolchain.toml (= the SLC's rustc).
NIGHTLY ?= nightly-2026-12-17
ARCH ?= $(shell uname -m | sed 's/arm64/aarch64/')
FUZZ_TARGETS := identifier_escape connection_options pushdown_parse compile compile_vs_reference \
                patterns_property like_to_regex bolt_to_exasol adapter_call
FUZZ_SECONDS ?= 1800
BASE ?= origin/main
PYTHON ?= python3
# The Python linter runs through uv, so nothing is installed globally.
RUFF ?= uvx ruff@0.17.8
ZIZMOR ?= zizmor
# mypy needs pyexasol importable for its types; PYTHON is the interpreter that has it.
MYPY ?= uvx mypy@2.5.0
MYPY_PYTHON ?= $(shell command -v $(PYTHON))
MUTANTS_PACKAGES := --package neo4j-vs-core --package neo4j-vs-bolt
MUTANTS_SHARD ?= 0/1

.PHONY: quality lint-workflows lint-python lint-types mutants mutants-diff fmt clippy docs test deny machete layering exclusions coverage coverage-update baseline-check \
        fuzz-replay fuzz build-so verify-so release neo4j-it e2e e2e-adapter e2e-graph e2e-diff e2e-diff-random \
        e2e-catalogue e2e-perf e2e-perf-full e2e-bug001 e2e-max-rows e2e-suites

quality: lint-workflows lint-python lint-types fmt clippy docs test deny machete layering exclusions coverage fuzz-replay

# GitHub Actions security audit (zizmor): template injection, persisted credentials, unpinned actions.
lint-workflows:
	$(ZIZMOR) --offline --min-severity=low .github

# The end-to-end suites, the example and the gate scripts (ruff.toml).
lint-python:
	$(RUFF) check .

# Type check of the same Python (mypy.ini: default checking, not --strict).
lint-types:
	$(MYPY) --python-executable $(MYPY_PYTHON)

fmt:
	cargo fmt --all --check

clippy:
	cargo clippy --locked --workspace --all-targets --all-features -- -D warnings

docs:
	RUSTDOCFLAGS="-D warnings" cargo doc --locked --workspace --no-deps --document-private-items

# Unit, golden and property tests. Golden snapshots never update silently: CI=true makes insta fail on change.
test:
	CI=true cargo test --locked --workspace

deny:
	cargo deny --locked check

machete:
	cargo machete crates

layering:
	scripts/check_layering.sh

exclusions:
	scripts/check_coverage_exclusions.sh

# Property and live tests are compiled out under instrumentation (cfg(coverage)), so they cannot inflate numbers.
coverage:
	cargo +$(NIGHTLY) llvm-cov --locked --workspace --lcov --output-path lcov.info
	cargo +$(NIGHTLY) llvm-cov report --json --output-path coverage.json
	$(PYTHON) scripts/coverage_ratchet.py coverage.json lcov.info

coverage-update: coverage
	UPDATE=1 $(PYTHON) scripts/coverage_ratchet.py coverage.json lcov.info

# A PR may only raise floors: compares with the baseline on $(BASE).
baseline-check:
	mkdir -p target
	git show $(BASE):coverage-baseline.toml > target/base-coverage-baseline.toml
	$(PYTHON) scripts/baseline_only_rises.py target/base-coverage-baseline.toml coverage-baseline.toml

# cargo-fuzz defaults to the platform its own binary was built for; CI installs a static musl build, whose
# target the sanitizers refuse. Fuzz for the nightly compiler's host instead.
FUZZ_TRIPLE ?= $(shell rustc +$(NIGHTLY) -vV 2>/dev/null | sed -n 's/^host: //p')

fuzz-replay:
	cd fuzz && for t in $(FUZZ_TARGETS); do cargo +$(NIGHTLY) fuzz run --target $(FUZZ_TRIPLE) $$t corpus/$$t -- -runs=0 -timeout=10 || exit 1; done

# Nightly: $(FUZZ_SECONDS) s per target; new findings land in fuzz/artifacts/ and must become regression seeds.
fuzz:
	cd fuzz && for t in $(FUZZ_TARGETS); do \
	  opt=""; if [[ -f dictionaries/$$t.dict ]]; then opt="-dict=dictionaries/$$t.dict"; fi; \
	  cargo +$(NIGHTLY) fuzz run --target $(FUZZ_TRIPLE) $$t corpus/$$t -- -max_total_time=$(FUZZ_SECONDS) -timeout=10 $$opt || exit 1; done

# Mutation testing (.cargo/mutants.toml lists the reasoned exceptions). Nightly runs every mutant in shards
# (MUTANTS_SHARD=k/n, k from 0); a PR runs the mutants in the lines it changes.
mutants:
	cargo mutants $(MUTANTS_PACKAGES) --no-shuffle --shard $(MUTANTS_SHARD)

mutants-diff:
	mkdir -p target
	git diff $$(git merge-base $(BASE) HEAD) -- crates > target/mutants.diff
	if [[ -s target/mutants.diff ]]; then cargo mutants $(MUTANTS_PACKAGES) --no-shuffle --in-diff target/mutants.diff; \
	else echo "no Rust changes since $(BASE)"; fi

build-so:
	scripts/build_so.sh $(ARCH)

verify-so:
	scripts/verify_so.sh $(ARCH)

# A local release (docs/releasing.md): both architectures built and verified, then packaged with SHA256SUMS.
release:
	for a in x86_64 aarch64; do scripts/build_so.sh $$a && scripts/verify_so.sh $$a || exit 1; done
	scripts/package_release.sh

neo4j-it:
	@if [[ -z "$${NEO4J_TEST_URI:-}" ]]; then echo "set NEO4J_TEST_URI (and NEO4J_TEST_PASSWORD)" >&2; exit 2; fi
	cargo test --locked -p neo4j-vs-bolt --test neo4j_live
	cargo test --locked -p neo4j-vs-udf --test neo4j_live

e2e:
	$(PYTHON) tests/e2e/smoke.py $(ARCH)

# Needs the fixture graph and the prototype's virtual schema NEO_RS (tests/e2e/adapter_e2e.py); run after e2e.
e2e-adapter:
	$(PYTHON) tests/e2e/adapter_e2e.py

# End-to-end suites. The graphs: a Neo4j container loaded by tests/e2e/load_graph.sh, reached by Exasol through the
# CONNECTION NEO4J_E2E_CONNECTION (default NEO4J_READER) or, with NEO4J_E2E_ADDRESS set, one the suites create.
NEO4J_E2E_CONTAINER ?= neo4j-e2e
NEO4J_E2E_PORT ?= 7687
DIFF_QUERIES ?= 2000
DIFF_SEED ?= $(shell date +%Y%m%d)
PERF_TREND ?= perf-trend.jsonl
e2e-graph:
	NEO4J_PASSWORD="$${NEO4J_E2E_PASSWORD:?set NEO4J_E2E_PASSWORD}" tests/e2e/neo4j_up.sh $(NEO4J_E2E_CONTAINER) $(NEO4J_E2E_PORT)
e2e-diff:
	$(PYTHON) -I tests/e2e/differential.py seeded
e2e-diff-random:
	$(PYTHON) -I tests/e2e/differential.py random $(DIFF_QUERIES) $(DIFF_SEED) --out=differential-$(DIFF_SEED).json
e2e-catalogue:
	$(PYTHON) -I tests/e2e/catalogue.py
e2e-perf:
	$(PYTHON) -I tests/e2e/perf.py smoke
e2e-perf-full:
	$(PYTHON) -I tests/e2e/perf.py full --trend=$(PERF_TREND)
e2e-bug001:
	$(PYTHON) -I tests/e2e/bug001_probe.py
# After e2e: the suites that finish in minutes (CI's exasol-e2e job).
# Needs NEO4J_E2E_ADDRESS and NEO4J_E2E_PASSWORD: it creates its own CONNECTION with max_rows=3.
e2e-max-rows:
	$(PYTHON) tests/e2e/max_rows.py

e2e-suites: e2e-diff e2e-catalogue e2e-perf e2e-bug001
