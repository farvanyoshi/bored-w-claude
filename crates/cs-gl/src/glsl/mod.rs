//! The compiler of GLSL ES 1.00 and 3.00.
//!
//! [`lex`] runs the preprocessor, [`parse`] builds the tree, [`compile`]
//! checks it and turns it into the values of [`ir`], with every function
//! written out where it is called, and `Ir::finish` makes the program that
//! `exec` runs.

pub mod compile;
pub mod functions;
pub mod ir;
pub mod lex;
pub mod parse;
pub mod types;

use std::fmt;

/// Why a shader doesn't compile.
#[derive(Debug, Clone, PartialEq)]
pub struct Error {
    pub line: u32,
    pub text: String,
}

impl Error {
    pub fn new(line: u32, text: impl Into<String>) -> Error {
        Error {
            line,
            text: text.into(),
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{}: {}", self.line, self.text)
    }
}

pub(crate) fn err<T>(line: u32, text: impl Into<String>) -> Result<T, Error> {
    Err(Error::new(line, text))
}
