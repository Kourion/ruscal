# ruscal

ruscal draws the call graph of a C++20, Rust or Python project. It groups
functions by module, follows calls through function pointers and closures,
updates while you edit, and exports any view to draw.io.

| Modules | One module | Function pointers |
|---|---|---|
| ![Module overview of the C++ sample](docs/overview.png) | ![The devices module of the C++ sample](docs/module.png) | ![Function values flowing into indirect calls](docs/pointers.png) |

## Install

On Ubuntu under WSL:

```bash
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh   # Rust 1.95 or newer
rustup component add rust-src                                     # for Rust projects
sudo apt install build-essential clang libclang-dev               # for C++ projects
sudo apt install libgl1 libegl1 libxkbcommon-x11-0 libwayland-client0 \
                 libwayland-egl1 libx11-6 libxcursor1 libxrandr2 libxi6
./install.sh
```

`install.sh` builds ruscal and copies it to `~/.local/bin/ruscal`. If that
directory is not on your `PATH`, the script adds it in your shell's profile
(`~/.bashrc`, `~/.zshrc`, fish's `config.fish` or `~/.profile`). Open a new
terminal, and `ruscal` works from any directory. The first build takes a few
minutes. Run `./install.sh` again after pulling changes.

| Option | Effect |
|---|---|
| `--bin-dir DIR` | install to `DIR` instead |
| `--no-path` | leave the shell profile alone |
| `--uninstall` | remove the installed binary |

Without the script, `cargo build --release` builds
`./target/release/ruscal`. Python projects need no clang.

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
to fit, and press `Alt+Left` to go back.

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

### Tags instead of arrows

A module that everything calls, such as logging, fills the picture with
arrows. Select it and press Treat as utility, or start with
`--utility logging`. The module moves to a corner, and each caller gets a tag
with its name. External libraries, such as CMake packages and Rust crates,
appear the same way. The View menu sets which library tags to show.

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

### Export

Export, in the top bar, saves the view as `.drawio.svg` or `.drawio.png`. Both
open in draw.io as editable diagrams.

### Options

| Option | Effect |
|---|---|
| `--open VIEW` | start in `modules`, `module:<path>` or `pointers` |
| `--utility MODULE` | show this module as tags, repeatable |
| `--libraries none\|added\|all` | which library tags to show, `added` by default |
| `--language LANG` | analyse `cpp`, `rust` or `python`, repeatable |
| `--report` | print the call graph as text and exit |
| `--export FILE` | save the `--open` view as `.svg` or `.png` and exit |
| `--compile-commands FILE` | use this compilation database |
| `--exclude DIR` | skip a directory, repeatable |
| `--editor CMD` | open source locations with CMD, such as `"code -g {file}:{line}"` |

`ruscal --help` lists every option.

### Troubleshooting

- If ruscal cannot find libclang, set `LIBCLANG_PATH`, for example to
  `/usr/lib/llvm-21/lib`.
- If the window stays black on an older WSLg, set `LIBGL_ALWAYS_SOFTWARE=1`.
- ruscal uses the `compile_commands.json` in the root, in `build/` or in
  another build directory at the root, such as `build_sa/`. Pass
  `--compile-commands` to choose one. A database whose paths point elsewhere,
  such as one built on Windows, is ignored, and the log says so.
- Without a database ruscal scans the root and skips build directories: those
  named `build`, `out` or `target`, and those that hold `CMakeCache.txt`,
  `build.ninja` or `compile_commands.json`. For Python it also skips virtual
  environments (folders with a `pyvenv.cfg`), `site-packages`,
  `dist-packages` and `__pycache__`.
- A project under `/mnt/c` updates once a second, because WSL sends no file
  events there.

## Python projects

A module is a package: a folder with an `__init__.py`. The files of folders
inside it without an `__init__.py` of their own belong to it too, and files
outside every package belong to the root module. A module is named after its
import name, so `src/pantry/kitchen` is `pantry/kitchen`.

The `__init__.py` decides what a package offers. With an `__all__`, the names
it lists are public. Without one, every name in the `__init__.py` and in the
package's files that does not start with `_` is public. Methods of a public
class are public unless their name starts with `_`.

Libraries are what the project declares in `pyproject.toml`, `uv.lock` and
`uv.toml`. ruscal reads all three and lists every library any of them names,
so nothing is lost when they disagree. In `pyproject.toml` it reads
`[project]` dependencies, optional dependencies, dependency groups, and uv's,
Poetry's and PDM's own tables. A library that the project declares but never
imports is listed as "declared, not used". Python has no includes, so a
module that imports a library and calls nothing in it gets the faint tag,
marked "imported, nothing called". The packages installed in a virtual environment
inside the project, such as `.venv`, tell ruscal which import name belongs
to which library, such as `yaml` to PyYAML. Without them, ruscal guesses from the names.

Python decides little before the program runs, so ruscal follows what the
code says: imports, constructor calls, `self`, `super()`, type annotations,
and the functions and lambdas assigned to variables, attributes and
containers. A method call on an object whose class it cannot tell reaches
every project method of that name, drawn as a dependent call, unless more
than eight classes define one. A call through a variable that could hold
more than 64 functions has no targets, and the report says how many such
variables there are.

When a folder holds a Python project and a C++ or Rust project, ruscal asks
on opening which one to analyse. C++ and Rust are analysed together, Python
on its own. `--language` answers ahead of time, and `--report` and
`--export` need it in that case.

## Rust projects

| The Rust sample, with `log` as a utility | ruscal on its own code |
|---|---|
| ![Overview of the Rust sample](docs/rust-overview.png) | ![The analysis module of ruscal](docs/self-analysis.png) |

## How it works

[ARCHITECTURE.md](ARCHITECTURE.md) explains the analysis, the layout and the
code.

## License

All rights reserved. See [LICENSE](LICENSE).
