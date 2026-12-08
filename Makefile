PY ?= python

.PHONY: test lint type check validate

test:
	$(PY) -m pytest

lint:
	ruff check src tests

type:
	mypy

validate:
	openspec validate --all --strict

check: lint type test