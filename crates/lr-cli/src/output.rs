//! `println!` and `eprintln!` of this crate: the standard ones that take the line of a running step
//! away first (see [`crate::commands::slow`]). They shadow the standard macros, so no output of a
//! command can land on that line.

macro_rules! println {
    () => {
        $crate::commands::slow::between(b"\n", || ::std::println!())
    };
    ($($arg:tt)*) => {{
        let text = ::std::fmt::format(::std::format_args!($($arg)*));
        $crate::commands::slow::between(b"\n", || ::std::println!("{text}"))
    }};
}

macro_rules! eprintln {
    () => {
        $crate::commands::slow::between(b"\n", || ::std::eprintln!())
    };
    ($($arg:tt)*) => {{
        let text = ::std::fmt::format(::std::format_args!($($arg)*));
        $crate::commands::slow::between(b"\n", || ::std::eprintln!("{text}"))
    }};
}
