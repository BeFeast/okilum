# Projects Help

`setup.md` supplies the written instructions in the Projects Help sheet.
`index.html` presents the same instructions on the website. The Help button
is available before the first project exists.

## Website integration

Install the canonical guide in the Okilum website source tree. Then run its
normal build and deployment.

```sh
python3 docs/help/projects/install-site.py /path/to/okilum-site
```

## Verification

```sh
python3 docs/help/projects/check.py
```

The checker validates asset references, matching written instructions and
idempotent site installation. The shell test opens the Help sheet with and
without projects and checks that opening it leaves the vault untouched.
