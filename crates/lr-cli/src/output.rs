macro_rules! println {
    () => {
        println!("")
    };
    ($($arg:tt)*) => {{
        let text = ::std::fmt::format(::std::format_args!($($arg)*));
        $crate::commands::slow::between(b"\n", || {
            let written = ::std::io::Write::write_fmt(
                &mut ::std::io::stdout(),
                ::std::format_args!("{text}\n"),
            );
            let _ = $crate::commands::slow::unread(written, ());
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
            let written = ::std::io::Write::write_fmt(
                &mut ::std::io::stderr(),
                ::std::format_args!("{text}\n"),
            );
            let _ = $crate::commands::slow::unread(written, ());
        })
    }};
}
