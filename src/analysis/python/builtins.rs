//! The names Python itself provides: standard library modules, built-ins and
//! the methods of built-in types.

/// Top-level modules of the standard library (CPython 3.13, and those
/// removed in recent versions).
pub(super) const STDLIB: &str = "__future__ _thread abc aifc antigravity argparse array ast asynchat asyncio asyncore \
    atexit audioop base64 bdb binascii bisect builtins bz2 cProfile calendar cgi cgitb \
    chunk cmath cmd code codecs codeop collections colorsys compileall concurrent \
    configparser contextlib contextvars copy copyreg crypt csv ctypes curses dataclasses \
    datetime dbm decimal difflib dis distutils doctest email encodings ensurepip enum \
    errno faulthandler fcntl filecmp fileinput fnmatch fractions ftplib functools gc \
    genericpath getopt getpass gettext glob graphlib grp gzip hashlib heapq hmac html http \
    idlelib imaplib imghdr imp importlib inspect io ipaddress itertools json keyword \
    lib2to3 linecache locale logging lzma mailbox mailcap marshal math mimetypes mmap \
    modulefinder msilib msvcrt multiprocessing netrc nis nntplib nt ntpath nturl2path \
    numbers opcode operator optparse os ossaudiodev pathlib pdb pickle pickletools pipes \
    pkgutil platform plistlib poplib posix posixpath pprint profile pstats pty pwd \
    py_compile pyclbr pydoc pydoc_data pyexpat queue quopri random re readline reprlib \
    resource rlcompleter runpy sched secrets select selectors shelve shlex shutil signal \
    site smtpd smtplib sndhdr socket socketserver spwd sqlite3 sre_compile sre_constants \
    sre_parse ssl stat statistics string stringprep struct subprocess sunau symtable sys \
    sysconfig syslog tabnanny tarfile telnetlib tempfile termios textwrap this threading \
    time timeit tkinter token tokenize tomllib trace traceback tracemalloc tty turtle \
    turtledemo types typing unicodedata unittest urllib uu uuid venv warnings wave weakref \
    webbrowser winreg winsound wsgiref xdrlib xml xmlrpc zipapp zipfile zipimport zlib \
    zoneinfo";

/// Built-in functions and types.
pub(super) const BUILTINS: &str = "abs aiter all anext any ascii bin bool breakpoint bytearray bytes callable chr \
    classmethod compile complex delattr dict dir divmod enumerate eval exec exit filter \
    float format frozenset getattr globals hasattr hash help hex id input int isinstance \
    issubclass iter len list locals map max memoryview min next object oct open ord pow \
    print property quit range repr reversed round set setattr slice sorted staticmethod \
    str sum super tuple type vars zip __import__ NotImplemented Ellipsis";

/// Methods of the built-in types `str`, `bytes`, `list`, `dict`, `set` and
/// `tuple`: called on an object of unknown type, they are taken for these.
pub(super) const VALUE_METHODS: &str = "add append capitalize casefold center clear copy count decode difference \
    difference_update discard encode endswith expandtabs extend find format format_map \
    fromkeys get index insert intersection intersection_update isalnum isalpha isascii \
    isdecimal isdigit isdisjoint isidentifier islower isnumeric isprintable isspace \
    issubset issuperset istitle isupper items join keys ljust lower lstrip partition pop \
    popitem remove removeprefix removesuffix replace reverse rfind rindex rjust rpartition \
    rsplit rstrip setdefault sort split splitlines startswith strip swapcase \
    symmetric_difference symmetric_difference_update title translate union update upper \
    values zfill";

/// Container methods that store their arguments in the container.
pub(super) const INSERTS: &str =
    "append extend insert add update setdefault appendleft extendleft put put_nowait";

/// Container methods that hand out what the container holds.
pub(super) const GETTERS: &str = "get pop popleft popitem setdefault values items copy get_nowait";

/// Library functions that hand their arguments back (wrapped) instead of
/// calling them.
pub(super) const WRAPPERS: &str = "partial partialmethod wraps cast copy deepcopy list tuple set frozenset dict sorted \
    reversed iter next chain OrderedDict defaultdict deque ChainMap MappingProxyType field \
    staticmethod classmethod property cached_property cache lru_cache";

/// Whether `name` is one of the whitespace-separated words of `list`.
pub(super) fn listed(list: &str, name: &str) -> bool {
    list.split_whitespace().any(|w| w == name)
}

pub(super) fn is_builtin(name: &str) -> bool {
    listed(BUILTINS, name)
        || (name.starts_with(|c: char| c.is_ascii_uppercase())
            && [
                "Error",
                "Exception",
                "Warning",
                "Exit",
                "Interrupt",
                "Iteration",
            ]
            .iter()
            .any(|s| name.ends_with(s)))
}
