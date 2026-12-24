//! Python の標準ライブラリの、トップレベルの公開モジュールの一覧。

/// Python 3.9〜3.14 のどの版にもある名前 (`sys.stdlib_module_names` の、`_` で始まらないもの)。一部の版に
/// しか無い名前 (`tomllib`・`distutils`・`parser` など) は、無い版では配布物や workspace のモジュールを
/// 指しうるので入れない。`builtins` も、利用者が属性を足す使い方があるので入れない。
///
/// 二分探索するので、バイト順に並べる。
#[rustfmt::skip]
const MODULES: &[&str] = &[
    "abc", "antigravity", "argparse", "array", "ast", "asyncio", "atexit", "base64", "bdb",
    "binascii", "bisect", "bz2", "cProfile", "calendar", "cmath", "cmd", "code", "codecs",
    "codeop", "collections", "colorsys", "compileall", "concurrent", "configparser",
    "contextlib", "contextvars", "copy", "copyreg", "csv", "ctypes", "curses", "dataclasses",
    "datetime", "dbm", "decimal", "difflib", "dis", "doctest", "email", "encodings",
    "ensurepip", "enum", "errno", "faulthandler", "fcntl", "filecmp", "fileinput", "fnmatch",
    "fractions", "ftplib", "functools", "gc", "genericpath", "getopt", "getpass", "gettext",
    "glob", "graphlib", "grp", "gzip", "hashlib", "heapq", "hmac", "html", "http", "idlelib",
    "imaplib", "importlib", "inspect", "io", "ipaddress", "itertools", "json", "keyword",
    "linecache", "locale", "logging", "lzma", "mailbox", "marshal", "math", "mimetypes", "mmap",
    "modulefinder", "msvcrt", "multiprocessing", "netrc", "nt", "ntpath", "nturl2path",
    "numbers", "opcode", "operator", "optparse", "os", "pathlib", "pdb", "pickle",
    "pickletools", "pkgutil", "platform", "plistlib", "poplib", "posix", "posixpath", "pprint",
    "profile", "pstats", "pty", "pwd", "py_compile", "pyclbr", "pydoc", "pydoc_data", "pyexpat",
    "queue", "quopri", "random", "re", "readline", "reprlib", "resource", "rlcompleter",
    "runpy", "sched", "secrets", "select", "selectors", "shelve", "shlex", "shutil", "signal",
    "site", "smtplib", "socket", "socketserver", "sqlite3", "sre_compile", "sre_constants",
    "sre_parse", "ssl", "stat", "statistics", "string", "stringprep", "struct", "subprocess",
    "symtable", "sys", "sysconfig", "syslog", "tabnanny", "tarfile", "tempfile", "termios",
    "textwrap", "this", "threading", "time", "timeit", "tkinter", "token", "tokenize", "trace",
    "traceback", "tracemalloc", "tty", "turtle", "turtledemo", "types", "typing", "unicodedata",
    "unittest", "urllib", "uuid", "venv", "warnings", "wave", "weakref", "webbrowser", "winreg",
    "winsound", "wsgiref", "xml", "xmlrpc", "zipapp", "zipfile", "zipimport", "zlib",
    "zoneinfo",
];

/// `name` が標準ライブラリのトップレベルのモジュールの名前か。
pub(crate) fn is_standard_library(name: &str) -> bool {
    MODULES.binary_search(&name).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn python_standard_library_table_is_sorted_and_public() {
        assert!(MODULES.windows(2).all(|pair| pair[0] < pair[1]));
        assert!(MODULES.iter().all(|name| {
            !name.starts_with('_') && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        }));
        for name in ["abc", "cProfile", "math", "os", "subprocess", "zoneinfo"] {
            assert!(is_standard_library(name), "{name}");
        }
        for name in [
            "builtins",
            "__main__",
            "sitecustomize",
            "usercustomize",
            "distutils",
            "parser",
            "tomllib",
            "numpy",
            "Math",
            "os.path",
            "",
        ] {
            assert!(!is_standard_library(name), "{name}");
        }
    }
}
