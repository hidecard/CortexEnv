# Cybersecurity lab (defensive)

Password-strength estimation, SHA-256 hashing, and auth-log brute-force detection. Defensive only: nothing here attacks a system.

## Run

```bash
python3 lab.py
```

Stdlib-only Python 3.10+. The same `lab.py` can be submitted to
CortexEnv as a Python execution (`POST /v1/execute`, language
`python`) — it needs no network and no files.

## Exercises

1. Add a dictionary-word penalty to the entropy estimate.
2. Flag IPs that fail against many different usernames (password spraying).
3. Hash with a salt and explain why unsalted hashes are weak for passwords.
