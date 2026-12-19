# Distribution contract tests

Run from the repository root using an isolated environment:

```sh
python3 -m venv .venv-distribution
.venv-distribution/bin/python -m pip install -r scripts/tests/requirements.txt
.venv-distribution/bin/python -m unittest discover -s scripts/tests -v
```

Python 3.11 and newer use the built-in `tomllib`. Python 3.9/3.10 use the maintained `tomli` backport declared in the requirements file. No test assertions are replaced or skipped because of the Python version.

The production Windows ZIP payload-checker test additionally needs PowerShell (`pwsh` or `powershell`) on `PATH`. Without it, that single test reports an explicit skip; the other contracts still run.

On Windows, use `.venv-distribution\Scripts\python.exe` in place of `.venv-distribution/bin/python`.
