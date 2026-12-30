<!-- prose-check -->
# Papers

This directory holds the protocol's formal papers, a whitepaper and a technical specification, written in LaTeX.

Each release attaches both papers as PDFs, built from the release's commit. The build pins its TeX engine and every
TeX file it reads. A commit therefore builds to the same PDF bytes from any checkout path.

## Usage

The build runs on Linux on x86_64 and on macOS on Apple silicon. It needs bash, curl, tar, git, and either
`sha256sum` or `shasum`. Build both papers from the repository's root:

```shell
scripts/build-papers.sh out/papers
```

The command writes `whitepaper.pdf`, `specification.pdf` and `SHA256SUMS` into `out/papers`, and prints the SHA-256 of
each PDF. The output directory must be new or empty.

The first build downloads Tectonic 0.17.0, a TeX engine, into `target/papers/tectonic`, and checks the archive
against its SHA-256. Tectonic then downloads the TeX Live 2022 files that the papers read, about 44 MB, into
`target/papers/cache`. A first build therefore takes one to two minutes. A later build reuses the cache and takes a
few seconds.

Each PDF records the time of the checkout's latest commit as its creation date. To record another date, set
`SOURCE_DATE_EPOCH` to a time in seconds since 1 January 1970.

### Adding a package

The build checks every TeX file it reads against `papers/bundle.lock`, which lists each file's SHA-256. A paper that
loads a new package therefore fails the build, and the build lists the files that the lock lacks. A new TikZ library
has the same effect. To pin the new files, run:

```shell
scripts/build-papers.sh --update-lock out/papers
```

The command empties the cache, builds both papers, and writes the lock from the files that the build read. **Review
the lock's diff before you commit it.** Each new line pins a file that every later build trusts.

## Layout

| Path | Contents |
|---|---|
| `whitepaper/` | The whitepaper's source |
| `specification/` | The technical specification's source |
| `shared/` | The layout that both papers share, `monkeytrading.sty`, their bibliography, `references.bib`, and their figures |
| `bundle.lock` | The SHA-256 of every TeX file that the build reads |

Each paper's source `papers/<name>/<name>.tex` builds into `<name>.pdf`. The build puts `shared/` on Tectonic's search
path. A paper therefore loads `\usepackage{monkeytrading}`, includes a figure with `\input{figures/<figure>}`, and
takes its citations from `references`. Every figure is drawn in TikZ in its source file, so the directory holds no
image files.

## Testing

CI builds both papers twice, from two checkouts at different paths, and fails if the two builds differ by a byte. The
second build also runs in another time zone. The run's artifacts keep the PDFs of both builds.

The release workflow builds the papers twice in the same way, on two separate machines. It attaches the PDFs to the
release, with their SHA-256 in `papers.SHA256SUMS`.

## Citing

Cite a paper by the release that attaches it, since each release tag identifies one build of both PDFs. For the
whitepaper, the BibTeX entry is:

```bibtex
@techreport{monkeytrading-whitepaper,
  author = {{The monkeytrading authors}},
  title = {monkeytrading: a verifiable market for contracts for difference},
  institution = {monkeytrading},
  type = {Whitepaper},
  number = {<tag>},
  year = {<year>},
  url = {https://github.com/monkey-trading/engine/releases/tag/<tag>},
}
```

Replace `<tag>` with the release's tag, such as `v1.2.0`, and `<year>` with the year of that release. For the
specification, use the title `monkeytrading: technical specification` and the type `Technical specification`.

## License

Licensed under the Apache License, Version 2.0, whose text is in [LICENSE](../LICENSE).
