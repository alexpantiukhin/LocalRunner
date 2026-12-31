//! `println!` and `eprintln!` of this crate: they take the line of a running step away first
//! (see [`crate::commands::slow`]) and drop a line that nobody can read instead of panicking, so a
//! command whose reader went away still finishes its work. They shadow the standard macros, so no
//! output of a command can land on that line.

macro_rules! println {
    () => {
        println!("")
    };
    ($($arg:tt)*) => {{
        let text = ::std::fmt::format(::std::format_args!($($arg)*));
        $crate::commands::slow::between(b"\n", || {
            let _ = ::std::io::Write::write_fmt(
                &mut ::std::io::stdout(),
                ::std::format_args!("{text}\n"),
            );
        })
    }};
}

macro_rules! eprintln {
    () => {
        eprintln!("")
    };
    ($($arg:tt)*) => {{
        let text = ::std::fmt::format(::std::format_args!($($arg)*));
        $crate::commands::slow::between(b"\n", || {
            let _ = ::std::io::Write::write_fmt(
                &mut ::std::io::stderr(),
                ::std::format_args!("{text}\n"),
            );
        })
    }};
}
