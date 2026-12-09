use cloneyard_api::repo::Licence;
use serde_json::Value as Json;
use toml::{Table, Value as Toml};

use crate::files::Files;

/// Where a title must be, in a licence text with its whitespace collapsed.
const TITLE_CHARS: usize = 1000;

/// Each licence the scan knows, by a phrase of its title and a phrase anywhere in its text.
const LICENCES: [(&str, &str, &str); 11] = [
    (
        "AGPL-3.0",
        "gnu affero general public license version 3",
        "",
    ),
    (
        "LGPL-3.0",
        "gnu lesser general public license version 3",
        "",
    ),
    ("GPL-3.0", "gnu general public license version 3", ""),
    ("GPL-2.0", "gnu general public license version 2", ""),
    ("MPL-2.0", "mozilla public license version 2.0", ""),
    ("Apache-2.0", "apache license version 2.0", ""),
    (
        "Unlicense",
        "",
        "this is free and unencumbered software released into the public domain",
    ),
    ("MIT", "", "permission is hereby granted, free of charge"),
    (
        "ISC",
        "",
        "distribute this software for any purpose with or without fee is hereby granted",
    ),
    ("BSD-3-Clause", "", "neither the name of"),
    (
        "BSD-2-Clause",
        "",
        "redistribution and use in source and binary forms",
    ),
];

/// The `license` of a top-level manifest, or else the licence a top-level licence file holds.
pub(crate) fn licence(files: &mut Files<'_>) -> anyhow::Result<Option<Licence>> {
    for file in [
        "Cargo.toml",
        "package.json",
        "composer.json",
        "pyproject.toml",
    ] {
        let Some(text) = files.text(file)? else {
            continue;
        };
        if let Some(id) = declared(file, &text) {
            return Ok(Some(Licence {
                id: Some(id),
                file: file.to_owned(),
            }));
        }
    }
    let Some(file) = files.paths().into_iter().find(|path| {
        let upper = path.to_ascii_uppercase();
        !path.contains('/')
            && (["LICENSE", "LICENCE", "COPYING"]
                .iter()
                .any(|name| upper.starts_with(name))
                || upper == "UNLICENSE")
    }) else {
        return Ok(None);
    };
    let id = files.text(&file)?.and_then(|text| matched(&text));
    Ok(Some(Licence {
        id: id.map(str::to_owned),
        file,
    }))
}

/// The `license` field of a manifest, as it writes it.
fn declared(file: &str, text: &str) -> Option<String> {
    if matches!(file, "package.json" | "composer.json") {
        let json: Json = serde_json::from_str(text).ok()?;
        return match json.get("license")? {
            Json::String(id) => Some(id.clone()),
            Json::Array(ids) => Some(
                ids.iter()
                    .filter_map(Json::as_str)
                    .collect::<Vec<_>>()
                    .join(" OR "),
            ),
            _ => None,
        };
    }
    let table: Table = text.parse().ok()?;
    let field = if file == "Cargo.toml" {
        table
            .get("package")
            .and_then(|package| package.get("license"))
            .or_else(|| table.get("workspace")?.get("package")?.get("license"))
    } else {
        table.get("project")?.get("license")
    }?;
    match field {
        Toml::String(id) => Some(id.clone()),
        Toml::Table(table) => table.get("text")?.as_str().map(str::to_owned),
        _ => None,
    }
}

/// The SPDX id of a licence text, by its title and a phrase of its own.
pub(crate) fn matched(text: &str) -> Option<&'static str> {
    let text = text
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    let start: String = text.chars().take(TITLE_CHARS).collect();
    LICENCES
        .iter()
        .find(|(_, title, phrase)| start.contains(title) && text.contains(phrase))
        .map(|(id, _, _)| *id)
}

#[cfg(test)]
mod tests {
    use cloneyard_api::repo::Licence;

    use super::{licence, matched};
    use crate::files::tests::files;

    fn found(listed: &[(&str, &str)]) -> Option<Licence> {
        licence(&mut files(listed)).unwrap()
    }

    fn from(id: Option<&str>, file: &str) -> Licence {
        Licence {
            id: id.map(str::to_owned),
            file: file.to_owned(),
        }
    }

    #[test]
    fn knows_each_licence_of_its_table_by_its_text() {
        let texts = [
            "GNU AFFERO GENERAL PUBLIC LICENSE\n   Version 3, 19 November 2007\n... GNU General Public License ...",
            "GNU LESSER GENERAL PUBLIC LICENSE\n   Version 3, 29 June 2007",
            "GNU GENERAL PUBLIC LICENSE\n   Version 3, 29 June 2007\n... version 3 of the GNU Affero General Public License ...",
            "GNU GENERAL PUBLIC LICENSE\n   Version 2, June 1991",
            "Mozilla Public License Version 2.0\n==================================",
            "\n                                 Apache License\n                           Version 2.0, January 2004",
            "This is free and unencumbered software released into the public domain.",
            "MIT License\n\nCopyright (c) 2026 Acme\n\nPermission is hereby granted, free of charge, to any person",
            "ISC License\n\nPermission to use, copy, modify, and/or distribute this software for any\npurpose with or without fee is hereby granted",
            "Redistribution and use in source and binary forms, with or without\nmodification ... 3. Neither the name of the copyright holder",
            "Redistribution and use in source and binary forms, with or without\nmodification, are permitted",
        ];

        assert_eq!(
            texts.map(matched),
            [
                "AGPL-3.0",
                "LGPL-3.0",
                "GPL-3.0",
                "GPL-2.0",
                "MPL-2.0",
                "Apache-2.0",
                "Unlicense",
                "MIT",
                "ISC",
                "BSD-3-Clause",
                "BSD-2-Clause"
            ]
            .map(Some)
        );
    }

    #[test]
    fn an_unknown_licence_file_is_named_without_an_id() {
        assert_eq!(
            found(&[("LICENSE.txt", "All rights reserved.\n")]),
            Some(from(None, "LICENSE.txt"))
        );
    }

    #[test]
    fn a_manifest_s_license_comes_before_a_licence_file_and_keeps_its_form() {
        assert_eq!(
            found(&[
                (
                    "Cargo.toml",
                    "[workspace.package]\nlicense = \"AGPL-3.0-only\"\n"
                ),
                ("LICENSE", "GNU AFFERO GENERAL PUBLIC LICENSE\nVersion 3"),
            ]),
            Some(from(Some("AGPL-3.0-only"), "Cargo.toml"))
        );
    }

    #[test]
    fn reads_the_license_of_each_kind_of_manifest() {
        assert_eq!(
            [
                found(&[("package.json", r#"{"license": "MIT"}"#)]),
                found(&[(
                    "composer.json",
                    r#"{"license": ["MIT", "GPL-3.0-or-later"]}"#
                )]),
                found(&[(
                    "pyproject.toml",
                    "[project]\nlicense = { text = \"BSD-3-Clause\" }\n"
                )]),
                found(&[(
                    "COPYING",
                    "GNU GENERAL PUBLIC LICENSE\nVersion 2, June 1991"
                )]),
                found(&[("docs/LICENSE", "MIT")]),
            ],
            [
                Some(from(Some("MIT"), "package.json")),
                Some(from(Some("MIT OR GPL-3.0-or-later"), "composer.json")),
                Some(from(Some("BSD-3-Clause"), "pyproject.toml")),
                Some(from(Some("GPL-2.0"), "COPYING")),
                None,
            ]
        );
    }
}
