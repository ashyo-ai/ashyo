use std::error::Error;
use std::fmt;

/// A source reading the same as the error before it (a pass-through wrapper) is written once.
pub struct Chain<'a>(pub &'a (dyn Error + 'static));

impl fmt::Display for Chain<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut text = self.0.to_string();
        f.write_str(&text)?;
        let mut source = self.0.source();
        while let Some(error) = source {
            let next = error.to_string();
            if next != text {
                write!(f, "; caused by: {next}")?;
            }
            text = next;
            source = error.source();
        }
        Ok(())
    }
}
