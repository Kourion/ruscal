# ruscal

ruscal draws the call graph of a C++20, Rust or Python project. It groups
functions by module, follows calls through function pointers and closures,
updates while you edit, and exports any view to draw.io.

| Modules | One module | Function pointers |
|---|---|---|
| ![Module overview of the C++ sample](docs/overview.png) | ![The devices module of the C++ sample](docs/module.png) | ![Function values flowing into indirect calls](docs/pointers.png) |

## Install

On Linux, WSL included, run from a clone of this repository:

```bash
./install.sh
```

`install.sh` installs what ruscal needs, builds it, copies it to
`~/.local/bin/ruscal` (or the directory given as its argument) and adds that
directory to `PATH` in your shell's profile when needed. The first build takes
a few minutes; run it again after pulling changes.

- Rust 1.95 or newer. When `cargo` is missing, the script installs it with
  [rustup](https://rustup.rs), with the standard library's source, which Rust
  projects need. Update an older one with `rustup update`.
- System packages: a C compiler for the build, clang for C++ projects, and the
  OpenGL, X11, Wayland and xkbcommon libraries the window opens. With apt
  (Debian, Ubuntu), dnf (Fedora) or pacman (Arch), the script installs those
  that are missing, using `sudo`. With another package manager, or to install
  them yourself, set `RUSCAL_SKIP_PACKAGES=1`; `install.sh` lists the
  packages for each.
- The build compiles ruscal's C parts with `cc`, the compiler that links
  ruscal, even when `CC` names another compiler, such as Intel's `icx` in a
  oneAPI container.

## Use

```bash
ruscal path/to/project
```

ruscal reads `compile_commands.json` for C++ when the project has one,
`Cargo.toml` for Rust, and the `.py` files for Python. C++ sources can end in `.cpp`, `.cc` or `.cxx`, and
headers in `.h`, `.hpp` or `.hh`. A C++ module is a directory. ruscal also
understands split layouts, where public headers sit in `include/<module>` and
sources in `src/<module>`, at the root or inside a component such as
`googletest/`. Try the C++
sample in `examples/hearth`, the same program in the split layout in
`examples/hearth-split`, the Rust sample in `examples/kiln`, or the Python
sample in `examples/pantry`.

- The start view shows one box per module. A module is a directory in C++, a
  Rust module in Rust, and a package, a folder with an `__init__.py`, in
  Python.
- Double-click a module to see its functions and what they call.
- Double-click a function to keep only what it reaches.
- Function pointers, in the top bar, shows where function values flow. Pick a
  call in the sidebar to see what it can reach.

Click a box for details. Drag to pan, scroll to zoom, double-click empty space
to fit, and press `Alt+Left` to go back. `Ctrl+-` and `Ctrl++` make the whole
window smaller and larger (`Ctrl+=` and `Ctrl+;` also enlarge it, for US and
Japanese keyboards), and `Ctrl+0` resets it.

A call that the compiler could not resolve, for example in an inactive
`#ifdef` block or in a file whose headers were not found, still shows up when
its name matches a project function. It is drawn as a long grey dash and
marked "by name". A function that clang misreads because a parameter type
comes from a missing header, such as a logging wrapper's
`info(spdlog::format_string_t<Args...> fmt, Args&&... args)`, is read from the
source text instead, so the calls to it show up the same way.

| One function | Everything that reaches one call |
|---|---|
| ![Focus on RuleEngine::evaluate](docs/focus.png) | ![What reaches the call sensor_()](docs/call-site.png) |

### Circular dependencies

Cycles, in the top bar, opens a window that lists the modules or files that
depend on each other in a loop; the button counts them. Click a loop to
highlight its boxes and arrows in the graph, and to see each link with the
first place of each kind of link, which opens in the editor.

A link is an include, a forward declaration, an import or a call. A loop is
plain when includes, imports at module level and direct calls close it. It is
hidden when it closes only through a trick that lets the language accept it:

- a forward declaration (`class Bus;`) in place of an include,
- a Python import inside a function or under `if TYPE_CHECKING:`,
- a call made at run time: virtual, through a function pointer or callable,
  or generic, and calls found by name. Untick Calls at run time to leave
  these out.

Hidden links are dashed in the graph. Rust compiles a crate's modules
together, so a loop of Rust modules needs no trick; the window says so. In
the Files list, a header and the source file of the same name count as one.

### Tags instead of arrows

A module that everything calls, such as logging, fills the picture with
arrows. Select it and press Treat as utility, or start with
`--utility logging`. The module moves to a corner, and each caller gets a tag
with its name. The modules below its directory become part of it: with `util`
a utility, `util/math` and `util/text/ascii` have no box of their own, calls
into them carry the `util` tag, and opening one of them opens `util`. A
directory that holds modules but no files of its own works the same way:
right-click it in the sidebar tree, or start with `--utility third_party`, and
`third_party/a` and `third_party/b` become one utility module `third_party`.
Its indirect calls leave the sidebar list until you open the module. External
libraries, such as CMake packages and Rust crates, appear the same way. The
View menu sets which library tags to show.

The Libraries panel of the start view lists every library that
`target_link_libraries` links, even one the code never uses, and every
library whose headers a module includes. A module that includes a library
but calls nothing in it carries a faint tag with a small "i" in its corner.
A call counts even where the library's headers were not found, when it is
written with the library's namespace, such as `spdlog::info(…)` or
`cv::imread(…)`, or follows `using namespace cv;`. Naming a library function
without calling it, as in a table of function pointers or a callback, counts
as using the library. Libraries that vcpkg or `FetchContent` put inside the
project, such as `vcpkg_installed/`, stay libraries, and when ruscal scans
the directory it finds the headers vcpkg installed there.
Each library box says how many modules call it and how many only include it,
or that it is linked and not used. Libraries that are called come first, then
those only included, then those only linked. A module's own view lists the
libraries its files include.

![The C++ sample with util as a utility module](docs/utility.png)

### Functions nothing connects

Some functions have no arrow in a module's view, because nothing in the
project calls them and they call nothing in it. The `to_json` and
`from_json` hooks of nlohmann/json are typical: only the library's templates
call them, and its `NLOHMANN_DEFINE_TYPE_*` macros write one pair per type.
Press Hide unconnected in the top bar, or tick it in the View menu, to leave
them out of the module's view; the button counts what it hides. Tags do not
count as arrows, nor does a call to itself. A function you focused on stays.
Start with `--hide-unconnected` to have it on from the start, and in an
export.

To leave a function out for good, start with `--exclude-function NAME`. NAME
is the short name or the qualified name, and `*` stands for any run of
characters: `--exclude-function to_json --exclude-function from_json`, or
`--exclude-function "app::detail::*"`. The function disappears from every
view and from `--report`, with the lambdas written inside it, the calls to
and from it and the function values it passes around. The log says how many
functions each pattern left out, and warns when one matches none.

### Export

Export, in the top bar, saves the view as `.drawio.svg` or `.drawio.png`. Both
open in draw.io as editable diagrams.

### Options

| Option | Effect |
|---|---|
| `--open VIEW` | start in `modules`, `module:<path>` or `pointers` |
| `--utility MODULE` | show this module, or this directory of modules, as tags, repeatable |
| `--libraries none\|added\|all` | which library tags to show, `added` by default |
| `--language LANG` | analyse `cpp`, `rust` or `python`, repeatable |
| `--report` | print the call graph as text and exit |
| `--export FILE` | save the `--open` view as `.svg` or `.png` and exit |
| `--compile-commands FILE` | use this compilation database |
| `--exclude DIR` | skip a directory, repeatable |
| `--jobs N` | use N threads to parse C++ files, resolve Rust and parse Python, one per core by default |
| `--no-shared-headers` | read the library headers again for every C++ file |
| `--exclude-function NAME` | leave out functions by name or qualified name, `*` as a wildcard, repeatable |
| `--hide-unconnected` | start with functions without arrows hidden in module views |
| `--editor CMD` | open source locations with CMD, such as `"code -g {file}:{line}"` |

`ruscal --help` lists every option.

### Troubleshooting

- If ruscal cannot find libclang, set `LIBCLANG_PATH`, for example to
  `/usr/lib/llvm-21/lib`.
- ruscal reads the library headers a project includes once, before its C++
  files. A file that configures a library with a macro, in a header of its
  own that it includes before the library's, then gets the library without
  that macro, and calls into it can go missing. `--no-shared-headers` reads
  the library headers again for every file, which is slower.
- Under WSL, if the window stays black on an older WSLg, set
  `LIBGL_ALWAYS_SOFTWARE=1`.
- Where ruscal finds no GPU device, as in a dev container under WSL, it draws
  the window in software, which keeps Mesa from printing libEGL and ZINK
  warnings while it looks for one. Set `LIBGL_ALWAYS_SOFTWARE=0` to try the
  GPU anyway.
- ruscal uses the `compile_commands.json` in the root, in `build/` or in
  another build directory at the root, such as `build_sa/`. Pass
  `--compile-commands` to choose one. A database whose paths point elsewhere,
  such as one built on Windows, is ignored, and the log says so.
- A database written in a dev container names the project
  `/workspaces/<folder>`. ruscal reads that folder as the root, whatever the
  root is called outside the container. Headers installed only in the
  container are then not found, and the log names their directories: run
  ruscal inside the container to read them.
- Without a database ruscal scans the root and skips build directories: those
  named `build`, `out` or `target`, and those that hold `CMakeCache.txt`,
  `build.ninja` or `compile_commands.json`. For Python it also skips virtual
  environments (folders with a `pyvenv.cfg`), `site-packages`,
  `dist-packages` and `__pycache__`.
- Under WSL, a project under `/mnt/c` updates once a second, because WSL
  sends no file events there.

## Python projects

A module is a package: a folder with an `__init__.py`, with the files of
folders inside it that have none, named after its import name
(`src/pantry/kitchen` is `pantry/kitchen`). Files outside every package
belong to the root module. A package's `__init__.py` decides what is public:
the names in its `__all__`, or without one every name not starting with `_`.

Libraries are what `pyproject.toml`, `uv.lock` and `uv.toml` declare, all
three together. A library declared but never imported is "declared, not
used"; a module that imports a library and calls nothing in it gets the
faint "imported" tag.

ruscal follows imports, constructor calls, `self`, `super()`, annotations and
the functions and lambdas stored in variables, attributes and containers. A
method call on an object of unknown class reaches every project method of
that name, drawn as a dependent call.

When a folder holds a Python project and a C++ or Rust project, ruscal asks
on opening which one to analyse. `--language` answers ahead of time;
`--report` and `--export` need it then.

## Rust projects

| The Rust sample, with `log` as a utility | ruscal on its own code |
|---|---|
| ![Overview of the Rust sample](docs/rust-overview.png) | ![The analysis module of ruscal](docs/self-analysis.png) |

## How it works

[ARCHITECTURE.md](ARCHITECTURE.md) explains the analysis, the layout and the
code.

## License

All rights reserved. See [LICENSE](LICENSE).
