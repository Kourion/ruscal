# How ruscal works

ruscal reads a project, turns it into a program model of functions, calls and
function values, builds a view of that model, lays it out and draws it. This
document follows that path through the code.

## Threads

ruscal runs four threads:

1. The watcher collects file events and sends batches of changed files.
2. The analysis thread owns libclang, rust-analyzer and the Python parser.
   It waits for the languages to analyse, which the window asks for when a
   folder holds a Python project next to a C++ or Rust one, then turns each
   batch into a `model::Program`. It parses C++ files on parser threads, one
   per core, each with a libclang index of its own.
3. The graph thread turns the latest program and the latest request into a
   laid-out `scene::Scene`.
4. The window runs on the main thread. It draws scenes and sends requests,
   each naming a view and its options.

Parsing never blocks layout, and layout never blocks drawing.

## Modules

The modules talk only through two plain-data contracts, `model` and `scene`.

| Module | Job | Uses |
|---|---|---|
| `main` | wiring. It enters each module once, in order | all |
| `cli` | turns command-line arguments into plain values | none |
| `logging` | log records to stderr, a file and a ring buffer for the window | none |
| `model` | contract from analysis to graph: modules, functions, calls, slots, flows, library calls | none |
| `scene` | contract between graph and window: requests, boxes, edges, tags, panels, inspector text | none |
| `watcher` | debounced batches of changed files, from inotify or polling | logging |
| `analysis/` | turns a C++, Rust or Python project into a `model::Program` | model, logging |
| `graph/` | turns a program and a request into a `scene::Scene` | model, scene, logging |
| `ui/` | the window | scene, palette, logging |
| `palette` | colours, independent of any renderer | scene |
| `export/` | writes a scene as `.drawio.svg` or `.drawio.png` | scene, palette |
| `launcher` | opens a file location in an editor | none |
| `report` | the text of `--report` | model |

A module group has parts that make sense alone. Its `mod.rs` puts them in
sequence.

- `analysis/`: `project` tells which languages a folder holds, and finds the
  C++ files with their compiler flags, the Cargo manifest and the Python
  files. `cmake` reads which libraries the CMake files find and link, and
  `pyproject` the libraries a Python project declares. `extract` turns C++
  into facts and is the only user of libclang. `shared` picks the library
  headers that clang reads once for many files. `rust` turns Rust into facts
  and is the only user of rust-analyzer. `python/` turns Python into facts,
  in steps its `mod.rs` lists, and is the only user of tree-sitter. `link`
  merges the facts and calls `points_to`, a solver over integers that knows
  no language. `facts` is the vocabulary between them. `exclude` leaves
  the functions `--exclude-function` names out of the linked program.
- `graph/`: `views` decides what a view shows. `layout` places boxes and routes
  edges. `labels` places the call counts. `mod.rs` runs the loop and places the
  tags and the corner panels.
- `export/`: `drawio` writes draw.io XML, `svg` draws the scene, and `png`
  renders the SVG with resvg and embeds the diagram. `page` holds what
  `drawio` and `svg` share.
- `ui/`: `theme` converts the palette for egui, `shell` draws the panels and
  `canvas` draws the graph. Both return intents, which `mod.rs` applies.

## C++ analysis

libclang parses each translation unit. Sources end in `.cpp`, `.cc`, `.cxx`,
`.c++`, `.cp` or `.C`, and headers in `.h`, `.hh`, `.hpp`, `.hxx`, `.h++`,
`.ipp`, `.inl`, `.tpp` or `.tcc`. ruscal walks only declarations in files under
the project root.

A function belongs to the directory of the file that defines it. A split is a
directory with an `include/` (or `inc/`) and a `src/` (or `source/`, `lib/`)
child. The root can be one, and so can a component such as `googletest/`. In a
split at the root, `include/net` and `src/net` form one module `net`, and the
private header directory `src/net/include` belongs to `net` too. In a split
at `googletest/`, the module is `googletest/net`. When every public header of
a split sits in one folder that the sources lack, as in fmt's `include/fmt/`
with a flat `src/`, the sources belong to that folder's module.

A function is public when it is declared in a header, has external linkage, is
outside `detail`, `internal` and `impl` namespaces, and is a public member if
it is a member. In a split the header must be under its `include/`, so a
function declared only in `src/net/include` is internal. Everything else is
internal too, including anonymous namespaces.

ruscal looks for `compile_commands.json` in the root, then in `build/`, then
in the other directories at the root, preferring names that start with
`build`. A relative `directory` in the database is relative to the database
file. If the database lists no file under the root, for example because it
was generated on Windows or in a container, ruscal logs that and scans the
directory instead. A dev container is the exception: it mounts the project at
`/workspaces/<folder>`, so when the first entry lies there, ruscal reads that
folder as the root in every path of the database: `directory`, `file` and
the include flags. The log then warns about include directories that exist
only in the container, because their headers will be missing. The scan
matches extensions without regard to case, follows symlinked directories
once each, and skips build directories: those named `build`, `out`, `target`
or `cmake-build-*`, and any that hold `CMakeCache.txt`, `build.ninja` or
`compile_commands.json`. It also skips the
directories package managers fill with other projects' code: `vcpkg/`,
`vcpkg_installed/`, `_deps/` and `node_modules/`. What lies below them is a
library's, even inside the root. It parses each file with `-I` for the root,
for `include/` and for every `include/` directory between the file and the
root, and with `-isystem` for each `vcpkg_installed/<triplet>/include` (or
`vcpkg/installed/<triplet>/include`) up to four levels down, Linux triplets
first, as vcpkg's CMake toolchain would pass them. Every parse adds `-w`,
because clang would print a warning for each warning flag that only GCC
knows.

Most of a file's parse goes to the library headers it includes, the
standard library's first, and the files include much the same ones. ruscal
needs only their declarations: a call into a library is a library call, and
a function value handed to one is tracked where it is handed over. So it
reads those headers once into a precompiled header, in which clang skips
every function body it can do without. It keeps the bodies of `constexpr`
functions and of functions whose return type it deduces. Each file is then
parsed on top of that header, several times faster.

- The precompiled header holds every header that a project file includes
  with `<…>`, except those the project has a header of that name for, and
  those a file includes after defining or undefining a macro, which may
  configure them.
- Files whose arguments differ only in project include directories share
  one. Those directories are left out of its arguments, so no project file
  can end up in it, and ruscal checks that none did.
- Headers that do not precompile together are left out, found by halving
  the list.
- A file that forces an include of its own (`-include`) is parsed without
  it, and so is a file for which clang refuses it.
- `--no-shared-headers` turns this off.

ruscal parses one C++ file per core at once; `--jobs` sets the number.

When clang reports an `#include` it cannot find, and a project directory
holds that path, ruscal parses the file again with `-I` for that directory,
the one nearest to the file when several do. It repeats this up to three
times, because the headers it finds can include more. This works with a
compilation database too, which may come from another machine.

A header that stays missing, such as a library's that the build finds but the
database does not mention, costs more than its own declarations:

- clang stops instantiating templates after a fatal error or its twentieth
  error, so every parse passes `-ferror-limit=0` and asks libclang to keep
  going.
- A function whose parameter type comes from the missing header, such as
  `template <typename... Args> void info(spdlog::format_string_t<Args...> fmt,
  Args&&... args)`, reads to clang as a variable with an initialiser. Its body
  and every call to it vanish from the tree. ruscal reads such a declaration
  again from the source text: the name, a parameter list whose entries name a
  type and a parameter (an initialiser's arguments do not), then a body or
  `;`. The function is kept, and the search by name finds the calls to it and
  in it.
- A call whose arguments clang could not check stays as a recovery
  expression. If its callee names one project function, it is a direct call.
- Outside a template, a call to an overload set that clang left unresolved is
  a direct call when the set holds one project function. Several are left to
  the search by name.

| Call kind | Example | Resolved to |
|---|---|---|
| direct | `bus.publish(e)` | the callee. `make_unique<T>()` counts as a call to a constructor of `T` |
| virtual | `device->update(dt)` | the method and its overrides |
| function pointer | `task.run(ctx)`, `get_handler()(x)` | the functions that can reach the callee |
| member pointer | `(dev->*rule.then)()` | those functions and their overrides |
| callable | `std::function`, a template parameter, `std::invoke` | the functions that can reach the callable |
| direct | `parse(x)` on a local `struct { … } parse;` | the struct's `operator()` |
| dependent | `put(value)`, `this->put(value)` or `store.put(value)` with `value` of a template type | every project overload clang lists for that name |

In a template, `*it++`, `a * b` and `char(c)` on a template parameter are
calls to unknown operators or casts. ruscal counts them as unresolved and
does not list them as indirect call sites. It tells them apart from a call
through a value by their shape: an operator's first child is its first
operand, and a cast does not start with its callee.

A call into a function that clang places in a system header, because the
project passes its own directory with `-isystem`, still counts as a call to
that project function, once for each call site.

After a change, ruscal parses only the translation units that include a
changed file. Editing one source file takes about half a second.

## Rust analysis

A `Cargo.toml` in the root makes ruscal load the workspace with
rust-analyzer's library crates, which resolve names and types and expand
macros. The walk records the same facts as the C++ side.

Modules are Rust modules: `src/graph/layout.rs` is `graph/layout`. A function
is public when it is visible outside its own module.

| Call kind | Example | Resolved to |
|---|---|---|
| direct | `bus.publish(e)`, `opt.map(strip)` | the callee |
| direct, closure | `let f = \|x\| …; f(1)` | that closure, which has a type of its own |
| virtual | `job.run(ctx)` on `dyn Job` | the trait method and every implementation |
| generic | `job.run(ctx)` with `J: Job` | every implementation |
| function pointer | `(step.action)(ctx)` | the functions that can reach the callee |
| callable | `Box<dyn Fn>`, `F: Fn` | the functions that can reach the callable |

A closure that is stored, returned or passed to project code becomes a
function of its own, shown as λ. A closure passed straight to library code,
such as an iterator adapter or `thread::spawn`, stays part of its function.
ruscal leaves out `#[cfg(test)]` code. It does not run procedural macros or
build scripts. Files below a directory named `target` are skipped only when
that directory is a Cargo build directory, so a module may be called
`target`.

Before the walk, rust-analyzer resolves the names of the workspace's crates
and of everything they depend on, then infers the types in the workspace's
function bodies, on `--jobs` threads. The walk then finds those results
ready; they are the same whichever thread computed them. When no workspace
file names SIMD intrinsics (`arch::`, `simd`, `_mm`, `__m`), the x86
intrinsics in `core` are left out: they are 185,000 lines, more than the rest
of `core`, which every other crate waits for. A file edited to name them
brings them back.

The workspace stays loaded between runs. The first analysis of ruscal's own
code takes about 6 seconds on 4 cores, and later edits take 0.5 to 2 seconds.

![Function values in the Rust sample](docs/rust-pointers.png)

## Python analysis

tree-sitter parses every `.py` file, on `--jobs` threads, outside virtual environments and package
directories; after a change only the changed files are parsed again. A
package, a folder with an `__init__.py`, is a module named after its import
name (`src/pantry/kitchen` is `pantry/kitchen`), and its `__init__.py`
decides what is public.

`python` learns the classes of objects from constructor calls, `self`,
`super()`, annotations and return values, and walks the code three times:
two passes let these types settle across files, the third records the facts.
A call on an object of known class is virtual; one on an object of unknown
class reaches every project method of that name (a dependent call), unless
built-in types have one or more than 8 classes define one. Function values
in variables, attributes and containers make indirect calls, as in C++ and
Rust.

Imports of a library are its includes, and the window calls them
"imported". `pyproject` reads the declared libraries from `pyproject.toml`,
`uv.lock` and `uv.toml` and keeps every library any of them names.

## Calls found by name

The compilers resolve only the code they compile. A file that does not
compile cleanly, code in an inactive `#if` block, and macros rust-analyzer
cannot expand all hold calls that nobody resolves. `by_name` reads the body of
every function as text, with comments, strings and preprocessor lines blanked
out and `#if 0` blocks removed, and finds each `name(`, `a::b::name(` and
`x.name(` in it. Lambdas and closures inside a body are read as functions of
their own.

| Written | Matches |
|---|---|
| `a::b::name(…)` | functions whose qualified name ends with `a::b::name`, or that it ends with, as `software::net::send` does with `net::send` in a crate called `software`. A namespace alias in the file, as in `namespace log = krn::logging;`, is replaced first |
| `name(…)` | the functions of that name in the caller's own class or namespace, or in their parents, innermost first; then in a namespace the file names in `using namespace`; else the only free function of that name |
| `x.name(…)`, `p->name(…)` | a method of the caller's own class; then, on what `C::f()` returns, a method of `C`, as in `Logger::instance().get()`; else the only method of that name |

The last step skips a name that the project also calls in a library, such as
`size`, `push_back` or `get`. Of several equal matches, ruscal
keeps those whose file is nearest to the caller's. A match becomes a call of
kind "by name", drawn as a long grey dash, only where no other call joins the
same two functions and the compiler saw no call of that name on that line.

A constructor's body starts at its member initialisers. When clang drops them
all, because a member's type comes from a missing header, ruscal reads where
they start from the text, so `logger_(spdlog::stdout_color_mt("app"))` is
read too.

A C++ call that matches no project function can still be a library's, which
is how a library whose headers clang did not find gets its calls:

| Written | Library |
|---|---|
| `ns::name(…)`, `ns::C::name(…)` | the library of `ns`, after a namespace alias |
| `name(…)` after `using namespace ns;` | the library of `ns`, when it is the only library a `using namespace` names whose headers the file's translation units did not find. A name that starts with a capital or names a project function, variable, parameter or field is skipped |

The library of a namespace (or of a class outside any namespace) is, in
order: `std` for `std`; the library of the functions in it that the compiler
did resolve elsewhere (`LibraryCallFact::scope`); a library with the same name or
one differing by a version or suffix, or through a short list of aliases
(`cv` is `OpenCV`, `testing` is `GTest`), first among the libraries whose
headers were missing, then among all; else the only library whose headers the
file itself includes and clang did not find. A namespace or class of a
project function is never a library's. Where clang found a library's headers,
the calls it did not resolve are not counted again: `cv::Size(…)` is the
constructor of `cv::Size_`, already counted under that name.

## Function-pointer tracking

`points_to` is a flow-insensitive points-to analysis in the style of Andersen,
restricted to function values.

1. Slots hold function values: variables, parameters, return values and
   fields. A field is one slot for all objects of its type.
2. Sources create function values: `&f`, closures and lambdas.
3. Flows connect slots: assignment, initialisation, argument passing,
   `return`, loops and patterns. Containers pass values through, so whatever
   goes into `push_back` or `push` comes back out of iteration.
4. The solver propagates values until nothing changes. An indirect call site
   is a slot too, so a callback passed through another indirect call is still
   found.

A call site lists every function that may arrive there. In both samples, each
indirect call lists only functions that can arrive there.

## Libraries and utility modules

Each call into code outside the project records only the library name.

- C++ uses the header of the callee. The standard library is `std`, C and
  POSIX headers are `libc`, and other headers take their include directory's
  name. A name the project's CMake files give a library wins, so `pthread.h`
  becomes `Threads`, `openssl/ssl.h` becomes `OpenSSL` and `sqlite3.h`
  becomes `SQLite3`. A value that the compiler converts to a
  library type on its way into a parameter, such as a string literal into
  spdlog's format string, is no call of the caller's. A call in a template
  that waits for its arguments' types still names its library. A library
  function named as a value, not called, counts the same: `cv::equalizeHist`
  in a table of function pointers, a callback passed to a library, a
  `std::function` made from one. A file inside a package manager's directory
  (`vcpkg_installed/`, `_deps/`) is outside the project.
- Rust uses the crate, named after the direct dependency it comes through. The
  standard library crates are all `std`.
- Python uses the declared library the import belongs to, else its
  top-level package. The standard library is `std`.

`cmake` reads the names from every `CMakeLists.txt` and `*.cmake` file
outside build directories, without running CMake: the packages of
`find_package` and `pkg_check_modules`, and the libraries of
`target_link_libraries` and `link_libraries`.

- Targets the project defines with `add_library` or `add_executable`, and
  their aliases, are not libraries. Neither is a linked name that nothing
  calls or includes and that is also the name of a project module: the build
  files probably define it in a way ruscal does not read, such as a function
  of their own.
- `set`, `list(APPEND)`, `${PROJECT_NAME}`, `${CMAKE_DL_LIBS}` and
  `${CMAKE_THREAD_LIBS_INIT}` are expanded, and an unknown `${Foo_LIBRARIES}`
  stands for `Foo`. A generator expression counts as its value, so
  `$<$<CONFIG:Debug>:foo>` links `foo`. `if` conditions are not evaluated:
  every branch counts.
- A namespaced target is named after its namespace, so `OpenSSL::SSL` and
  `OpenSSL::Crypto` are one library `OpenSSL`. A `find_package` name that
  matches either part sets the spelling: `SQLite::SQLite3` after
  `find_package(SQLite3)` is `SQLite3`. `PkgConfig::GTK3` is `GTK3`. A
  package's targets without a namespace belong to it: after
  `find_package(OpenCV)`, `opencv_core` and `opencv_imgproc` are `OpenCV`.
- A header matches one of these names when it is spelled the same, ignoring
  case and a `lib` prefix, or through a short list of aliases, such as
  `bzlib` for `BZip2`; failing that, when one adds a version or a `_` or `-`
  suffix to the other (`sqlite3` and `SQLite`, `nlohmann` and
  `nlohmann_json`), or when a directory further up the header's path matches
  (`qt6/QtCore/qstring.h` is `Qt6`).

Every parse keeps libclang's detailed preprocessing record, which holds the
`#include` directives. `extract` follows them from the source file through
the project's own headers and records each project file's includes of
library headers, one per file and library. A header that clang did not find
counts only when its path names a library the CMake files name, such as
`spdlog/spdlog.h` for a linked `spdlog`, because a generated project header
would look the same. The model keeps the module of each include and whether
its header was found.

The graph thread treats utility modules and libraries alike. It removes their
arrows, adds a tag to each caller, and lists them in panels to the right of
the graph. A utility module takes in every module below its directory, the
outermost utility winning: `views` maps each module to the one it is shown
as, and every view, the sidebar tree and every link go through that map, so
a request for `util/math` opens `util`. A utility that names a directory
with modules below it but no files of its own, such as `third_party`, becomes
a module without files for the view, so it takes them in the same way. A
right-click on a directory or module in the sidebar tree makes it a
utility. The root never takes in other modules. The sidebar's list of indirect calls leaves out those a utility
module makes, unless the view is that module or in focus on the call. In
the overview, a module that includes a library but calls nothing in it gets
an include-only tag, drawn fainter with an "i" in its top right corner, and
the panel lists every linked library, used or not. Each
library box counts the modules that call it and those that only include it.
A module view lists in its panel the libraries that the module's files
include. A change to a CMake file analyses again, and when the library names
change every translation unit is parsed again, because headers are named
after them.

## Leaving functions out

`--exclude-function` works on the program, after linking and solving, so
function values still flow through an excluded function while the solver
runs. `analysis/exclude` then removes every function whose short or
qualified name matches a pattern (`*` for any run of characters), and the
lambdas written inside it. Their calls, library calls, indirect call sites
and flows go with them. Their slots stay, so slot ids stay valid, but hold
nothing. The rest is renumbered. Because the program itself changes,
`--report`, every view and every export agree.

Hide unconnected is a view option instead. `views` works out which of a
module's functions the view would draw an arrow to or from, with the rules
that draw the arrows, and leaves the others out before it makes any box.
Tags, which stand for arrows to utility modules and libraries, do not count,
and neither does a call to itself. A focused function always stays. The
scene counts what was left out, for the button.

## Layout

The layout picks an order with few crossings and draws no more than that order
needs.

1. Layers. Each box goes into a layer by its longest call path. Long edges get
   invisible waypoints.
2. Order. Barycentre and median sweeps from two starting orders, followed by
   neighbour swaps, keep the order with the fewest crossings. Then single
   boxes move to the place in their layer that crosses least, which can be
   several boxes away. The order after all moves, or else the one after the
   first move alone, replaces the first drawing only if its own drawing has
   fewer crossings, no longer edges, no more bends, and neither side more
   than 24 pixels larger. Otherwise the layout stays as the sweeps made it.
3. Placement. The Brandes-Köpf method lines each box up with the median of its
   neighbours, so call chains are straight.
4. Routing. Edges bend only at right angles. Edge ends on a box follow the
   order of their far ends. Horizontal pieces between two layers run on tracks
   12 pixels apart, ordered so that no pair crosses when it can avoid it.

A test over 3,000 random graphs checks that routing adds no crossing, and
another that the moves of single boxes only ever improve a drawing.

## Circular dependencies

`graph/cycles` finds loops of dependencies for every scene, between modules
and between files. Besides calls, the analysis records where project files
name other project files (`model::Dependency`):

- C++: each `#include` of a project header, and each forward declaration of
  a class, struct or union that another file defines. `extract` records the
  USR of the declaration and of every definition; `link` finds the file that
  defines it.
- Python: each import of a project module, with where it runs: at module
  level, inside a function or lambda (deferred), or in the body of
  `if TYPE_CHECKING:` (never at run time).
- Rust: calls only.

A file depends on another when it has any of these, or calls a function the
other defines; a module when one of its files does, with the modules below a
utility module counted as part of it. Each strongly connected group of more
than one member is a loop. A link is plain when it holds an include, an
import at module level, or a direct call in a file that does not import the
callee's module only inside a function or for type checkers. The plain links
alone give the plain loops; a loop with no member on one is hidden, one with
some members on one is partly hidden. Calls made at run time (virtual,
through pointers and callables, generic) and calls found by name are links
only in the half of the list computed with them, so the window can leave
them out. A header and the source file of the same name in one module are
not linked, since a pimpl header names a type its source defines and an
inline template calls into its source.

## draw.io export

The SVG keeps the diagram in the `content` attribute of its root element. The
PNG keeps it in a `tEXt` chunk named `mxfile`. Connectors use draw.io's orthogonal
style with the route's inner corners as waypoints: draw.io then draws them
exactly as routed (checked against draw.io's own renderer) and keeps them
orthogonal when boxes move. Midpoint-of-segment waypoints do not work: draw.io
reads each waypoint as a corner and adds its own bends. Tags are child shapes of their box.

## Sample projects

`examples/hearth` is a C++ home-automation controller, all of it in namespace
`krn`. Its cases include virtual dispatch, a C function pointer with a
`void*` context, `std::function` in a map of vectors, a designated-initialiser
table of pointers, a pointer to a virtual member function, `extern "C"`
functions in a namespace with a callback, a constrained template,
`std::invoke`, static initialisation and a `find_package(Threads)` library.
Its `logging` module wraps spdlog in a singleton with `debug`, `info` and
`error` templates, and every other function logs: public ones at info,
internal ones at debug, some errors too. Without spdlog's headers the
templates read as variables to clang; ruscal finds the same calls either way,
only of other kinds, and the tests pass with spdlog installed or not.

`examples/hearth-split` is the same program in the split layout. Each
module's public headers are in `include/<module>`, its sources in
`src/<module>`, and the declarations of its internal helpers in
`src/<module>/include`. The sources qualify every definition, as in
`void krn::devices::Lamp::turn_on()`, instead of opening a namespace block, and a
few helpers stay in anonymous namespaces. A test checks that every view of
both versions shows the same boxes and arrows: the overview, each module, the
pointer view, each function in focus and each indirect call. A second test
copies the split sample with `.cc` sources and `.h` headers and checks the same
for that copy.

`examples/kiln` is a Rust build runner. Its cases include `dyn Trait` and
generic dispatch, a trait default method, `Box<dyn Fn>` in a map of vectors,
function pointers pushed through a `&mut Vec`, a static table of `fn`
pointers, a returned function pointer, closures in generic parameters and
struct fields, calls inside a macro and test code.

`examples/pantry` is a Python kitchen: packages with and without `__all__`,
an abstract base class, a dict of functions, callbacks and lambdas, and
three dependency files that each declare libraries the others do not.

`cargo test` checks that the samples resolve every indirect call to the right
functions. `docs/examples/` holds draw.io exports of both samples and of
ruscal's own code, and `docs/ruscal-report.txt` is the `--report` output for
ruscal itself.

## Development

```bash
cargo test                                   # analysis, layout, export and the samples
cargo test stress -- --ignored --nocapture   # layout on 3,000 random graphs
cargo clippy
```

The rust-analyzer crates are pinned to 0.0.349, the newest release that builds
with Rust 1.95 to 1.97. `Cargo.lock` pins their `salsa` dependency to 0.28.2,
because later 0.28 releases do not compile with them. After `cargo update`,
run `cargo update -p salsa -p salsa-macros -p salsa-macro-rules --precise 0.28.2`.
