# Translating piko

This directory holds every text of piko, with one directory for each language. `en/` is the source.
You need no knowledge of Rust to translate.

| File | What it holds |
|---|---|
| `gui.ftl` | The graphical interface |
| `cli.ftl` | What the `piko` command prints |
| `help.ftl` | The `--help` text of the `piko` command |
| `updates.ftl` | The icon and the notification of available updates |
| `system.ftl` | The password dialog, and the entry of the application menu |
| `db.ftl`, `dbwrite.ftl`, `net.ftl`, `sig.ftl`, `solve.ftl`, `txn.ftl` | The errors and the reasons that the command and the interface both show |
| `size.ftl` | The units of a size, and the decimal mark |

## The format

The files use [Fluent](https://projectfluent.org/fluent/guide/). A message is a name, an equals
sign and a text:

```text
gui-updates-none = The system is up to date
```

- Translate the text. Never change the name.
- Keep each variable, such as `{ $package }`. You can move it in the sentence.
- A text on several lines has spaces at the start of each line after the first.
- A line that starts with `#` is a comment for you. It is not shown.

A text that depends on a number has one form for each plural of the language. Use the
[plural forms](https://www.unicode.org/cldr/charts/latest/supplemental/language_plural_rules.html)
of your language, which can be fewer or more than in English. The star marks the form for every
other number:

```text
updates-count = { $count ->
    [one] One update is available
   *[other] { $count } updates are available
}
```

A message with no translation shows in English.

## Correcting a translation

1. Change the text in the directory of the language.
2. If you changed `system.ftl`, run `just translations`. It copies the texts into the polkit policy
   and the desktop file. Add these two files to your change.
3. Run the checks:

```bash
cargo test -p piko-i18n -p piko-updates -p piko
```

```bash
cargo test -p piko-gui
```

The second command needs GTK 4 and libadwaita. The checks find a message that is missing, a name
that does not exist, a variable that differs, and a character that piko does not print.

To see the result, start a program in the language: `LC_ALL=fr_FR.UTF-8 cargo run -p piko -- --help`.

## Adding a language

1. Copy `en/` to a directory with the code of the language, such as `de/`, and translate each file.
2. Name the language in `crates/piko-i18n/src/language.rs`: a variant of `Language`, its place in
   `Language::ALL`, its code in `Language::tag`, and its line in `translations!`. No other code
   changes. If you do not write Rust, open the pull request without this step and say so.
3. Run `just translations`, then the checks above.

## Changing an English text

The English text belongs to the code. Some tests compare it with what the code prints, and the
English `help.ftl` is a copy of the comments of `crates/piko/src/cli.rs`. Open an issue if an English
text is wrong or not clear.
