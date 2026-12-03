# ruscal

ruscal holds callscope, a static call-graph explorer for C++20 and Rust
projects. callscope is written in Rust.

gprof measures where time goes, but its call graph is a long list of text.
callscope draws the call structure and groups it the way the code is grouped.
A module is a directory in C++ and a Rust module in Rust. The overview shows
which modules call which. Each module opens into its public functions, its
internal functions and the calls that leave the module, with the kind of each
call. callscope resolves calls through function pointers, member-function
pointers, `std::function`, closures, `dyn Fn` and template or generic
parameters by tracking where function values flow. The graph updates while you
edit, and every view exports to draw.io as an editable diagram.

The screenshots show the C++ sample project in `examples/hearth`.

| Overview | One module | Function-pointer flow |
|---|---|---|
| ![Module overview of the C++ sample](docs/overview.png) | ![The devices module of the C++ sample](docs/module.png) | ![Function values flowing into indirect call sites](docs/pointers.png) |

## Build and run on WSL

callscope targets Ubuntu 26.04 under WSL.

```bash
# Rust 1.95 or newer. The distribution's rustc can be older.
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh

# The C++ analysis needs libclang and the C++ standard headers.
sudo apt install build-essential clang libclang-dev

# The Rust analysis reads the standard library's sources, as rust-analyzer does.
rustup component add rust-src

# The window. WSLg provides the display, these are the client libraries.
sudo apt install libgl1 libegl1 libxkbcommon-x11-0 libwayland-client0 \
                 libwayland-egl1 libx11-6 libxcursor1 libxrandr2 libxi6

cargo build --release
./target/release/callscope examples/hearth
```

The first build takes several minutes because callscope compiles
rust-analyzer's crates into itself. The binary links only against libc. It
loads libclang, OpenGL, X11 and Wayland at run time, so the build needs no
`-dev` packages.

If callscope reports that it cannot find libclang, set `LIBCLANG_PATH` to the
directory that holds `libclang.so`, for example
`LIBCLANG_PATH=/usr/lib/llvm-21/lib`. If the window stays black on an older
WSLg, `LIBGL_ALWAYS_SOFTWARE=1` switches to Mesa's software renderer.

The window uses egui, not gpui. gpui draws through Vulkan only, and WSL2 has no
dependable Vulkan driver. egui's OpenGL backend runs on the GPU-accelerated
OpenGL that WSLg provides. All drawing code is in `src/ui/`, so a move to gpui
would not touch the analysis or the layout.

## Command line

```
callscope [ROOT] [options]

  --compile-commands FILE  compilation database. Default: ROOT/compile_commands.json or
                           ROOT/build/compile_commands.json, else -std=c++20 -IROOT
  --extra-arg ARG          extra clang argument for every file, repeatable
  --exclude DIR            directory name to skip, repeatable. build, out, cmake-build-*
                           and hidden directories are always skipped
  --utility MODULE         a module used almost everywhere, for example logging. Its callers
                           get a tag instead of an arrow and it moves to the corner. Repeatable
  --libraries WHICH        library tags: none, added (default: packages, include
                           directories, crates) or all (also std and libc)
  --open VIEW              start view: modules, module:<dir>[#<qualified fn>] or pointers[#<file:line>]
  --report                 print a text report and exit without a window
  --export FILE            write the --open view, default modules, to FILE and exit.
                           FILE ending in .svg gives a .drawio.svg, .png a .drawio.png
  --export-dir DIR         where the window's Export menu writes. Default: the current directory
  --poll                   poll for changes instead of using inotify. Automatic for /mnt/<drive> on WSL
  --editor CMD             open locations with CMD, for example "code -g {file}:{line}:{column}".
                           Default: VS Code when `code` is on PATH
  --log-level LEVEL        debug, info, warn or error
  --log-file FILE
```

callscope decides the project kind from ROOT. C++ sources make it a C++
project, and a `Cargo.toml` makes it a Rust project. A root with both gets both
analyses.

```bash
callscope ~/src/project                                   # the whole project
callscope ~/src/project --open "module:core#core::Scheduler::tick"
callscope ~/src/project --open "pointers#core/scheduler.cpp:22"
callscope ~/src/project --report > callgraph.txt          # no window
callscope ~/src/project --open module:core --export core.drawio.svg
callscope . --exclude examples --utility logging          # callscope itself, logging as tags
```

Windows programs that change files under `/mnt/c/` cause no inotify events
inside WSL. callscope detects such paths and polls once a second instead. A
project in the Linux file system is faster to analyse and to watch.

## Views

**Modules.** One box per module. An arrow bundles all calls from one module
into another, with one strand per kind of call. An orange dashed strand that
points up the picture is a callback: a lower module calls back into a higher
one through a pointer.

**Module.** Double-click a module to open it. Modules that call in are on the
left. The module's public functions, in orange, and its internal functions, in
grey, are in the middle. The functions of other modules that it calls are on
the right. Dashed amber links connect a virtual method to its overrides.
Dotted grey links connect a function to the lambdas or closures written inside
it.

**Focus.** Double-click a function to see only what it reaches inside its
module, who calls it, and where and how it leaves the module.

**Function pointers.** The functions whose address is taken are on the left.
The variables, fields, parameters and return values that hold them are in the
middle. The indirect call sites they reach are on the right. Pick a call site
in the sidebar, or double-click it, to keep only the paths into that site. The
functions on the left are then its possible targets.

| Focus on one function | What reaches one call site |
|---|---|
| ![Focus view of RuleEngine::evaluate](docs/focus.png) | ![Everything that reaches the call sensor_()](docs/call-site.png) |

A click selects a box or an arrow and fills the inspector on the right with
callers, callees, pointer sources and the places where a function's address is
taken. Every location in the inspector opens in your editor. When no editor is
set, callscope copies the location instead. Drag to pan, scroll to zoom and
double-click empty space to fit the view. `Alt+Left` goes back and `Esc`
clears the selection.

| Line | Call kind |
|---|---|
| solid grey | direct call |
| amber dotted | virtual dispatch |
| orange long dashes | function pointer or member-function pointer |
| light orange short dashes | callable object: `std::function`, closure, `dyn Fn`, template parameter, `std::invoke` |
| grey dotted | generic call: a template-dependent call, or a call through a Rust generic parameter that may reach any implementation |

## Utility modules and libraries

Some modules are called from almost everywhere, such as logging or a string
helper module. Their arrows cross the whole picture and add little. You can
mark such a module as a utility. Select it and press Treat as utility in the
inspector, or start callscope with `--utility logging`.

A utility module leaves the graph and moves to a panel in the top right
corner. Every box that calls it gets a small amber tag with the module's name,
so the callers stay visible. In a module view the tag sits on each function
that calls the utility. To bring the arrows back, press Show with arrows on
the corner box or use the View menu in the top bar.

callscope shows external libraries the same way. Each caller gets a grey tag,
there are no arrows, and the corner lists the libraries. Select a library in
the corner to see which modules use it and which of its functions they call. A
function's inspector lists its library calls with their source locations.
callscope does not analyse the code of the libraries.

callscope names a library as follows:

- C++: from the header of the called function. The C++ standard library is
  `std`, and C and POSIX headers are `libc`. Any other header takes the name of
  the directory below its include root, so `SDL2/SDL.h` is `SDL2`. A header
  directly in the include root takes its own name. When a `find_package` call in
  the project's CMake files names a matching package, the tag uses that name:
  `pthread.h` becomes `Threads` and `zlib.h` becomes `ZLIB`.
- Rust: the crate, named after the workspace's direct dependency that leads to
  it. `egui` comes through `eframe`, so its tag is `eframe`. `std`, `core` and
  `alloc` are all `std`.

By default only libraries that the project adds get tags: packages, include
directories and crates. Choose Library tags in the View menu, or pass
`--libraries all`, to tag `std` and `libc` too. `--libraries none` hides
library tags.

The screenshot shows the C++ sample after `util` was marked as a utility, with
all library tags on. `util` sits in the corner, and `app`, `rules` and
`devices` carry its tag.

![The C++ sample with util as a utility module](docs/utility.png)

The text report from `--report` has a LIBRARIES section. It counts, for each
module, the distinct functions it calls in each library.

## Layout

callscope first chooses a layout with few crossings, then draws the edges
without adding any.

1. Layers. Calls point down the picture, or to the right in module views.
   callscope reverses a few edges to break cycles and puts every box into a
   layer by the longest path to it. Long edges get invisible waypoints in the
   layers they pass.
2. Order within layers. Barycentre and median sweeps start from the natural
   order and from a depth-first order. After each sweep, neighbours swap places
   while a swap removes crossings. The order with the fewest crossings wins.
3. Placement. The Brandes-Köpf method puts each box level with the median of
   its neighbours. A chain of calls becomes one straight line. In a fan of
   three, the middle arrow runs straight and the other two run beside it. Long
   edges stay straight through the layers they pass.
4. Routing. Edges are straight lines with right-angle bends. The edge ends on
   one side of a box follow the order of their far ends, so edges never cross
   at a box. The ends shift to line up with their partners, which gives
   straight drops. A long edge moves onto the position of one of its ends, so it
   bends once instead of twice. Between two layers, the horizontal pieces run on
   separate tracks 12 pixels apart, like wires in a cable duct. Each pair of
   tracks takes the order that crosses fewer vertical pieces, and the gap grows
   to fit its tracks.

The drawing has the same number of crossings as the layer order. The tests
check this on random graphs. A stress test over 3,000 random graphs,
`cargo test stress -- --ignored`, finds no added crossing. In the C++ sample,
the overview, the `core`, `net` and `util/math` modules, the pointer views and
most focus views have no crossings. The dense `app` and `devices` modules keep
the crossings that their calls force. `--log-level debug` logs both numbers for
every view.

All boxes in one view have the same size. A long name ends in an ellipsis, and
the tooltip and the inspector show it in full. An edge that bundles several
call kinds draws one parallel strand per kind. Call counts sit on their edge,
clear of boxes and of each other.

## Export to draw.io

The Export menu in the top bar writes the current view as `.drawio.svg` or
`.drawio.png`. The SVG is a vector drawing that browsers and image viewers show
directly. The PNG is a raster image at twice the screen size.

Both files carry the diagram itself. The SVG keeps it in the `content`
attribute of its root element. The PNG keeps it in a `tEXt` chunk named
`mxfile`. draw.io and diagrams.net open either file as an editable diagram.
Every box is a shape, and every strand is an orthogonal connector attached to
its two shapes. Tags are child shapes that move with their box. draw.io stores
a hand-adjusted orthogonal connector as one waypoint per inner segment.
callscope writes its connectors the same way, so they stay orthogonal when you
move boxes.

The file name follows the breadcrumbs, for example
`callscope-modules-rules-ruleengine-evaluate.drawio.svg`. The top bar shows
where the file went, and a click on that notice copies the path.
`docs/examples/` holds exports of both sample projects and of callscope
itself.

## How the C++ analysis works

callscope parses each translation unit with libclang. It walks only
declarations in files under the project root and skips system headers.

**Modules and interfaces.** A function belongs to the directory of the file
that defines it. Some projects keep headers and sources in parallel `include/`
and `src/` trees. callscope then drops that first directory level, so
`include/net` and `src/net` form one module, `net`. A function is part of its
module's public interface when all of these hold:

- it is declared in a header,
- it has external linkage,
- it is outside any `detail`, `internal` or `impl` namespace,
- it is public, if it is a member.

Everything else is internal, including static functions, functions in
anonymous namespaces, private methods and lambdas.

| Call kind | Example | Resolved to |
|---|---|---|
| direct | `bus.publish(e)` | the callee. `make_unique<T>(…)` counts as a call to a constructor of `T` |
| virtual | `device->update(dt)` | the method and all its overrides, by class hierarchy analysis |
| function pointer | `task.run(ctx)`, `factory(name)`, `get_handler()(x)` | the functions that can reach the callee expression |
| member pointer | `(dev->*rule.then)()` | those functions and their overrides |
| callable | `handler(e)` on a `std::function`, `f(x)` on a template parameter, `std::invoke(f, i)` | the functions that can reach the callable |
| dependent | an unresolved call inside a template | every project overload with that name |

**Function-pointer tracking.** callscope runs a points-to analysis restricted to
function values. The analysis is flow-insensitive and inclusion-based, in the
style of Andersen.

1. Slots are places that can hold a function: variables, structured bindings,
   parameters, return values and fields. callscope tracks fields per field,
   not per object, so `Task::run` is one slot for all tasks.
2. Sources are expressions that create a function value: `&f`, `f` decaying to
   a pointer, `&Class::method` and lambdas.
3. Flows connect slots and sources. They come from initialisation and
   assignment, including designated and aggregate initialisation of project
   structs. They also come from constructor member initialisers, `return`,
   argument passing, range-`for` loops and structured bindings. Library
   containers and wrappers pass values through. Whatever goes into
   `push_back`, `operator[]`, `insert` or a `std::function` can come back out
   through iterators, `at()` or `->second`.
4. The solver propagates functions along the flows until nothing changes. An
   indirect call site is a slot too. When a site learns a new target, the
   call's arguments start to flow into the target's parameters. callscope
   therefore follows a callback that passes through another indirect call.

The result over-approximates: a call site lists every function that may arrive
there. In the C++ sample, each of the 13 indirect call sites lists the
functions that can arrive there and no others.

**Known limits.** Field-based tracking merges all objects of one type. Both
elements of a structured binding over a `std::pair` receive the contents of
the whole pair. callscope does not show callables handed to library algorithms,
such as `std::sort` or `std::thread`, as calls. Calls on dependent members
inside templates, such as `x.foo()` where `x` has a dependent type, stay
unresolved and are counted. callscope analyses macros as expanded and ignores
implicit calls such as destructors and operators on library types.

**Incremental updates.** callscope caches the facts of each translation unit
with the list of project files that unit saw. After a change it parses only the
units that include a changed file again. An edit to `registry.cpp` parses one
unit in about half a second. Linking and solving always run over the whole
program and take milliseconds. Views keep their focus across a new analysis
because functions and call sites have stable keys. callscope keys lambdas and
call sites by their enclosing function, not by their offset in the file.

## How the Rust analysis works

| The Rust sample: function pointers | callscope on itself, with logging as a utility |
|---|---|
| ![Function values in the Rust sample](docs/rust-pointers.png) | ![The analysis module group of callscope](docs/self-analysis.png) |

A `Cargo.toml` in the root makes callscope load the workspace with
rust-analyzer's library crates. Editors use the same crates for name
resolution, type inference, trait solving and macro expansion. The standard
library's sources come from the toolchain's `rust-src` component. The walk
records the same facts as the C++ side, so linking, points-to analysis, views
and export are shared.

**Modules and interfaces.** Modules are Rust modules. `src/graph/layout.rs` is
the module `graph/layout`, nested under `graph`. The crate root is `(root)`. In
a workspace with several crates, module paths start with the crate name. A
function is public when `pub`, `pub(crate)` or `pub(super)` makes it visible
outside its own module. A method in `impl Trait for T` is as visible as the
trait.

| Call kind | Example | Resolved to |
|---|---|---|
| direct | `bus.publish(e)`, `Type::new()`, `opt.map(strip)` | the callee. A function handed to library code counts as called by the function that hands it over |
| direct, closure | `let f = \|x\| …; f(1)` | that closure, because every closure has its own type |
| virtual | `job.run(ctx)` on `&dyn Job` or `Box<dyn Job>` | the default body of the trait method and every `impl Job for` |
| generic | `job.run(ctx)` with `J: Job`, or `self.name()` in a default method | every implementation |
| function pointer | `(step.action)(ctx)`, `pick(name)(ctx)` | the functions that can reach the callee |
| callable | `handler(e)` on `Box<dyn Fn>`, `f(x)` with `F: Fn`, `(self.attempt)()` | the functions that can reach the callable |

**Function values** flow as in C++: through locals, parameters, fields with one
slot per field, returns, `static` and `const` tables, and the patterns of
`let`, `match`, `for` and `if let`. Collections and wrappers pass values
through. `push`, `insert`, `set` and `send` put values in. `get`, `iter` and
iterator adapters give them back. `Box::new`, `Arc::new` and `Some` pass them
on. A value that a function puts into one of its parameters flows back to the
caller's argument, for example `hooks.push(f)` on a `&mut Vec` or `cell.set(f)`
on a shared `OnceLock`.

**Closures.** A closure that is stored, returned or handed to project code
becomes a function of its own, shown as λ. A closure written directly into a
call to library code runs inside that call. Examples are iterator adapters,
`thread::spawn` and `Option::map`. Such a closure stays part of the enclosing
function, and its calls count there. Its parameters receive what the receiver
holds, so in `tasks.iter().for_each(|t| (t.run)())` the call still finds the
functions stored in `Task::run`.

**Macros and generated code.** callscope expands macros, so `info!(…)` counts
as a call to the logging function. It leaves out `#[cfg(test)]` code. It does
not expand derives or other procedural macros and does not run build scripts.
A call to an item that only such code generates counts as unresolved. One
example is `Args::parse()` from `#[derive(Parser)]`.

**Speed.** The workspace stays loaded between runs, and callscope feeds only
changed files into it. The first analysis of callscope itself takes about 15
seconds. That time covers 30 files plus name resolution in all dependencies,
rust-analyzer included. After an edit, a new analysis takes 0.5 to 2 seconds. A
new file or a changed `Cargo.toml` loads the workspace again.

## Architecture

callscope runs four threads:

1. The watcher thread collects file events and sends batches of changed files.
2. The analysis thread owns libclang and rust-analyzer. It turns each batch
   into a `model::Program`.
3. The graph thread turns the latest program and the latest request from the
   window into a laid-out `scene::Scene`.
4. The window runs on the main thread. It draws scenes and sends requests that
   name a view and its options.

Layout never blocks drawing, and parsing never blocks layout. The graph canvas
and the panels share the main thread because egui draws on one thread.

The modules talk through two plain-data contracts, `model` and `scene`.

| Module | Job | Uses |
|---|---|---|
| `main` | wiring. It enters each module once, in order | all |
| `cli` | turns command-line arguments into plain values | none |
| `logging` | writes log records to stderr, a file and an in-memory ring for the window | none |
| `model` | the contract from analysis to graph: program, modules, functions, calls, slots, flows, library calls | none |
| `scene` | the contract between graph and window: requests, laid-out boxes, edges, tags, panels and inspector text | none |
| `watcher` | debounced batches of changed files, from inotify or polling | logging |
| `analysis/` | turns a C++ or Rust project into a `model::Program` | model, logging |
| `graph/` | turns a program and a request into a `scene::Scene` | model, scene, logging |
| `ui/` | the window | scene, palette, logging |
| `palette` | the colours, independent of any renderer | scene |
| `export/` | writes a scene as `.drawio.svg` or `.drawio.png` | scene, palette |
| `launcher` | opens a file location in an editor | none |
| `report` | turns a program into the text of `--report` | model |

The parts of a module group make sense alone. The group's `mod.rs` puts them in
sequence.

- `analysis/`: `project` finds what to analyse: the C++ files with their
  compiler flags, and the Cargo manifest. `extract` turns C++ into facts and is
  the only module that uses libclang. `rust` turns Rust into facts and is the
  only module that uses rust-analyzer. `link` merges the facts, assigns
  modules and visibility, and calls `points_to`, a generic solver over integers
  that knows neither language. `facts` is the vocabulary between them.
- `graph/`: `views` decides what a view shows. `layout` places boxes and routes
  edges and knows only boxes and arrows. `labels` finds free spots for the call
  counts. `mod.rs` runs the loop, gives all boxes of a view one size, and after
  layout places the tags and the corner panels.
- `export/`: `drawio` writes draw.io XML, `svg` draws the scene in the window's
  colours, and `png` renders that SVG with resvg and embeds the diagram. The
  window reaches the exporter through a closure that `main` builds, as it does
  for the editor launcher.
- `ui/`: `theme` converts the palette for egui, `intent` lists what the parts
  can ask for, `shell` draws the panels and `canvas` draws the graph. The parts
  return intents, and `mod.rs` applies them.

## Sample projects

### C++ sample: hearth

`examples/hearth` is a small home-automation controller. To build and run it:
`cmake -S examples/hearth -B build && cmake --build build && ./build/hearth`.
Each row is a case the analysis has to get right.

| Case | Where | What callscope shows |
|---|---|---|
| calls between modules through public headers | `app/controller.cpp` | overview edges from `app` to `core`, `devices`, `rules`, `net` and `util` |
| internal helpers: static, anonymous namespace, private | `util/text.cpp`, `util/math/stats.cpp`, `rules/` | grey internal boxes |
| nested directory module | `util/math/` | a module `util/math` of its own |
| overloads and recursion | `util::join`, `util::math::power` | separate boxes and a self loop |
| virtual dispatch | `device->update()` in `Controller::on_tick` | calls to `Device::update` and `Thermostat::update` |
| C function pointer in a struct field with a `void*` context | `core/scheduler` | `task.run(task.context)` reaches `on_tick` and the heartbeat lambda |
| non-capturing lambda converted with unary `+` | `controller.cpp:97` | a target of `task.run` |
| `std::function` in a map of vectors | `core/event_bus` | `handler(event)` reaches the three subscriber lambdas |
| designated-initialiser table of pointers, returned from a function | `devices/registry.cpp` | `factory(name)` reaches `make_lamp` and `make_thermostat` |
| `std::function` member set through `make_unique` and a constructor | `devices/thermostat` | `sensor_()` reaches `default_sensor` and the lambda in `step_load_devices` |
| `std::array` of `std::pair` with structured bindings | `rules/conditions.cpp` | `rule.when(reading)` reaches `too_cold`, `too_hot` and `always` |
| pointer to a virtual member function | `rules/rule_engine.cpp:43` | `(device->*rule.then)()` reaches `turn_on` and `turn_off` of `Lamp` and `Thermostat` |
| callback stored by a constructor | `RuleEngine(Resolver, void*)` | `resolve_(…)` reaches `Controller::resolve_device` |
| `extern "C"` API with a typedef'd callback | `net/transport` | `t->on_message(…)` reaches `Controller::on_message` |
| array of function pointers in a range-`for` | `Controller::start` | `step(*this)` reaches the three startup steps |
| constrained template that calls its parameter | `util::math::integrate` | `f(a)` reaches the lambda in `Thermostat::update` |
| `std::invoke` in a template | `util::math::repeat` | the call reaches the lambda in `Controller::report` |
| static initialisation | `rules/rule_engine.cpp` | a `[static init]` box that calls `builtin_condition_count` |
| an external CMake package | `find_package(Threads)` and `pthread_setname_np` in `app/main.cpp` | a `Threads` tag on `app` |

`callscope examples/hearth --report` prints all of it as text.

### Rust sample: kiln

`examples/kiln` is a small build runner. `cargo run` in its directory runs it.
It is a workspace of its own and has no dependencies. The screenshot shows its
overview with `log` as a utility.

![Overview of the Rust sample with log as a utility](docs/rust-overview.png)

| Case | Where | What callscope shows |
|---|---|---|
| calls between modules, private helpers | `jobs/builtin.rs` | `compile_units` is internal, and `announce` is public to its parent module |
| nested module | `util/math.rs` | module `util/math` under `util` |
| `dyn Trait` dispatch | `job.run(&mut ctx)` on `Box<dyn Job>` in `main` | virtual calls to `run` of `Compile`, `Test` and `Package` |
| generic dispatch and a trait default method | `run_all<J: Job>`, `Job::describe` | `job.describe()` reaches `Job::describe` and `Package::describe`, and `self.name()` reaches every `name` |
| `Box<dyn Fn>` in a map of vectors | `events.rs` | `handler(event)` reaches the closure and `report_done` from `main` |
| function pointers pushed through a `&mut Vec` | `jobs::install_hooks` | `hook("start")` reaches `audit` and `announce` |
| static table of `fn` pointers in a struct field | `jobs/steps.rs` | `(step.action)(ctx)` reaches `prepare` and `clean` |
| function that returns a function pointer | `jobs::pick` | `pick("clean")(&mut ctx)` reaches `prepare` and `clean` |
| closure and function passed to a generic parameter | `util::math::apply` | `f(x)` reaches two closures and `negate` |
| closure returned as `impl FnMut` | `util::counter` | `next()` reaches its closure |
| closure in a field of a generic struct | `util::Retry` | `(self.attempt)()` reaches the closure in `main` |
| closure called by name | `let square = \|x\| …` | a direct call to that closure |
| closures and functions handed to the standard library | `.map(\|j\| util::label(…))`, `.map(util::shout)`, `thread::spawn` | `main` calls `label`, `shout` and `print_all` |
| calls inside a macro | `log!(…)` | calls to `log::write` from every module, shown as `log` tags in the screenshot |
| test code | `#[cfg(test)] mod tests` | left out |

`cargo test` checks these results.

## callscope on itself

Run `callscope . --exclude examples --utility logging` in the repository to
see callscope's own call graph. `docs/examples/` holds exports of its views,
and `docs/callscope-report.txt` holds the full text report. The library tags
confirm the intended layering. Only `analysis/extract` uses `clang`, only
`analysis/rust` uses the rust-analyzer crates, only the `ui` modules use
`eframe`, and only `export/png` uses `resvg`.

## Development

```bash
cargo test      # solver, layout, labels, export, project scanning, both sample projects
cargo test stress -- --ignored --nocapture   # layout on 3,000 random graphs
cargo clippy
```

The rust-analyzer crates are pinned to 0.0.349, the newest release that builds
with Rust 1.95 to 1.97. Later releases need Rust 1.98. `Cargo.lock` pins their
`salsa` dependency to 0.28.2 because later 0.28 patch releases do not compile
with them. After a `cargo update`, run
`cargo update -p salsa -p salsa-macros -p salsa-macro-rules --precise 0.28.2`.
