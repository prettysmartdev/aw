# Errors

Every error aw shows has a stable code, a one-sentence message, a pointer into the manifest when one is involved, and a fix:

```
error[AW0213]: hook `fetch` was denied network access to api.example.com:443
  --> aw.toml:14:1
   |
14 | [[hook]]
15 | name = "fetch"
   |
help: grant it in the hook's permissions:
      permissions = { http = ["api.example.com:443"] }
```

Run with `-v` to see the underlying causes beneath an error, and `aw explain <code>` to read a code's entry below.

## Exit codes

| Code | Meaning | Error codes |
|---|---|---|
| 0 | Success | |
| 1 | Runtime failure | `AW02xx` |
| 2 | Invalid usage or configuration | `AW01xx`, `AW05xx` |
| 3 | Integrity failure | `AW03xx` |
| 4 | Not found | `AW04xx` |
| 130 | Interrupted | `AW0600` |
