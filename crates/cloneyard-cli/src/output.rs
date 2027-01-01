use std::fmt::Display;
use std::io::{self, BufRead, ErrorKind, Write};
use std::ops::Range;

/// Stdout, which drops what it gets once its reader is gone, so that a command still ends its work; only a flush tells.
pub(crate) struct Stdout(io::Stdout);

pub(crate) fn stdout() -> Stdout {
    Stdout(io::stdout())
}

impl Write for Stdout {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self.0.write(buf) {
            Err(error) if error.kind() == ErrorKind::BrokenPipe => Ok(buf.len()),
            written => written.map_err(|error| unwritten(&error)),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush().map_err(|error| unwritten(&error))
    }
}

fn unwritten(error: &io::Error) -> io::Error {
    io::Error::new(error.kind(), format!("cannot write to stdout: {error}"))
}

/// Prints `line` on stdout.
pub(crate) fn line(line: impl Display) -> io::Result<()> {
    writeln!(stdout(), "{line}")
}

/// Prints `line` on stderr, where a failure has nowhere left to go.
pub(crate) fn note(line: impl Display) {
    let _ = writeln!(io::stderr(), "{line}");
}

/// Asks `question` on `output` and gives the next line of `input` without the whitespace around it, or `None` at its end and when nobody reads the question.
pub(crate) fn prompt(
    question: impl Display,
    input: &mut impl BufRead,
    output: &mut impl Write,
) -> io::Result<Option<String>> {
    match write!(output, "{question}").and_then(|()| output.flush()) {
        Err(error) if error.kind() == ErrorKind::BrokenPipe => return Ok(None),
        asked => asked?,
    }
    let mut line = String::new();
    if input.read_line(&mut line)? == 0 {
        return Ok(None);
    }
    Ok(Some(line.trim().to_owned()))
}

/// The rows as lines of columns two spaces apart, the columns in `right` aligned to the right, without spaces at the end.
pub(crate) fn table(rows: &[Vec<String>], right: Range<usize>) -> Vec<String> {
    let mut widths: Vec<usize> = Vec::new();
    for row in rows {
        for (column, cell) in row.iter().enumerate() {
            let width = cell.chars().count();
            match widths.get_mut(column) {
                Some(widest) => *widest = (*widest).max(width),
                None => widths.push(width),
            }
        }
    }
    rows.iter()
        .map(|row| {
            let cells: Vec<String> = row
                .iter()
                .zip(&widths)
                .enumerate()
                .map(|(column, (cell, &width))| {
                    if right.contains(&column) {
                        format!("{cell:>width$}")
                    } else if column + 1 == row.len() {
                        cell.clone()
                    } else {
                        format!("{cell:width$}")
                    }
                })
                .collect();
            cells.join("  ")
        })
        .collect()
}

/// A count of tokens as people read it, such as `950`, `34.2k` or `1.5M`.
pub(crate) fn tokens(count: u64) -> String {
    match count {
        ..1000 => count.to_string(),
        1000..999_950 => {
            let tenths = (count + 50) / 100;
            format!("{}.{}k", tenths / 10, tenths % 10)
        }
        _ => {
            let tenths = count.saturating_add(50_000) / 100_000;
            format!("{}.{}M", tenths / 10, tenths % 10)
        }
    }
}

/// A cost in millionths of a US dollar, to four places below a dollar and to the cent from one.
pub(crate) fn cost(micros: u64) -> String {
    let ten_thousandths = micros.saturating_add(50) / 100;
    if ten_thousandths < 10_000 {
        return format!("$0.{ten_thousandths:04}");
    }
    let cents = micros.saturating_add(5_000) / 10_000;
    format!("${}.{:02}", cents / 100, cents % 100)
}

/// A number with its thousands apart, such as `2,000`.
pub(crate) fn grouped(number: u64) -> String {
    let digits = number.to_string();
    let mut grouped = String::new();
    for (at, digit) in digits.chars().enumerate() {
        if at > 0 && (digits.len() - at).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    grouped
}

#[cfg(test)]
mod tests {
    use super::{cost, grouped, table, tokens};

    #[test]
    fn a_grouped_number_has_a_comma_before_each_three_digits_from_the_right() {
        assert_eq!(
            [0, 999, 1000, 76_543, 1_234_567].map(grouped),
            ["0", "999", "1,000", "76,543", "1,234,567"]
        );
    }

    #[test]
    fn tokens_read_as_a_count_then_thousands_then_millions() {
        let shown = [
            0,
            999,
            1000,
            34_249,
            34_250,
            999_949,
            999_950,
            1_449_999,
            12_345_678,
            u64::MAX,
        ]
        .map(tokens);

        assert_eq!(
            shown,
            [
                "0",
                "999",
                "1.0k",
                "34.2k",
                "34.3k",
                "999.9k",
                "1.0M",
                "1.4M",
                "12.3M",
                "18446744073709.5M"
            ]
        );
    }

    #[test]
    fn a_cost_has_four_places_below_a_dollar_and_cents_from_one() {
        let shown = [
            0,
            49,
            6_704,
            452_349,
            999_949,
            999_950,
            1_234_567,
            12_300_000,
            u64::MAX,
        ]
        .map(cost);

        assert_eq!(
            shown,
            [
                "$0.0000",
                "$0.0000",
                "$0.0067",
                "$0.4523",
                "$0.9999",
                "$1.00",
                "$1.23",
                "$12.30",
                "$18446744073709.55"
            ]
        );
    }

    #[test]
    fn a_table_pads_its_columns_aligns_the_right_ones_and_ends_each_line_with_its_last_cell() {
        let rows = [
            vec!["CT-0001", "done", "2 in", "unsandboxed"],
            vec!["CT-0002", "working", "1.2k in"],
        ]
        .map(|row| row.into_iter().map(str::to_owned).collect::<Vec<String>>());

        let lines = table(&rows, 2..3);

        assert_eq!(
            lines,
            [
                "CT-0001  done        2 in  unsandboxed",
                "CT-0002  working  1.2k in",
            ]
        );
    }
}
