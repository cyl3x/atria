# A service in Rust

To add a native global from a crate of your own, when a [script service](../script-services.md) is not enough, take these steps. A script service fits a command's output or a file. A service in Rust fits what needs state, an event source of its own, or a library: it is an actor on the runtime's services thread, with typed actions and a generated Slint global. [`examples/custom-service`](../../../examples/custom-service) is the whole path in one crate.

Each step links the part of [writing a service](../../development/services.md) that holds its detail.

1. **Make the crate.** It depends on `atria-core`, and the binary depends on that and on `atria`. Nothing in it depends on Slint ([the parts of a service crate](../../development/services.md#the-parts-of-a-service-crate)).
2. **Write the state and the view.** The state is what the service publishes; the view projects it to the properties of the global ([state and view](../../development/services.md#state-and-view)):

   ```rust
   #[derive(Debug, Default, PartialEq, View)]
   #[view(global = "Counter")]
   pub struct CounterView {
       /// How often `bump` was called since the shell started.
       pub count: i32,
   }
   ```

3. **Write the action.** One type for each call a config makes ([actions](../../development/services.md#actions)):

   ```rust
   /// Adds one to `count`.
   #[derive(Debug, Action)]
   #[action(command)]
   pub struct Bump;
   ```

4. **Write the actor.** `start`, `surface` and a handler for each action ([the actor](../../development/services.md#the-actor)):

   ```rust
   impl Service for Counter {
       const NAME: &'static str = "counter";
       type Config = ();
       type State = CounterState;
       type Error = Infallible;

       fn surface(surface: &mut Surface<Self>) {
           surface.global::<CounterView>().action(Self::bump);
       }

       fn start((): &(), ctx: &mut Ctx<Self>) -> impl Future<Output = Result<Self, Infallible>> { /* … */ }
   }

   impl Counter {
       fn bump(&mut self, _: Bump, ctx: &mut Ctx<Self>) { /* … */ }
   }
   ```

5. **Register it in your binary.** The binary starts with `atria::run_helper()` and installs a `tracing` subscriber ([registration](../../development/services.md#registration)):

   ```rust
   let shell = Shell::builder()
       .service::<Counter>(())
       .config_dir(dir)
       .build()?;
   ```

   The environment variables `ATRIA_RENDERER` and `ATRIA_INPUT_METHOD` are read by the `atria` binary only; your binary passes the choice to `ShellBuilder::renderer` and `ShellBuilder::input_method`.

6. **Generate the Slint file.** `ui/counter.slint` is written from the Rust types and committed, and a test fails while it is out of date ([the generated file](../../development/services.md#the-generated-file)). A config imports it as `@atria/counter.slint`.
7. **Use it in a config.** `atria check` accepts this fragment only in a binary that registers the service:

   ```slint
   // a fragment: the service's global is imported from its own file
   import { Counter } from "@atria/counter.slint";

   export component Panel inherits LayerWindow {
       namespace: "counter";
       Text { text: @tr("count: {}", Counter.count); }
       TouchArea { clicked => { Counter.bump(); } }
   }
   ```

**Traps**
- A name another service declares makes `build` fail; a global follows the [library conventions](../../development/library-conventions.md).
- The service runs only while a counting window reads `Counter` or calls `bump` ([counting windows](../concepts.md#counting-windows)).

Reference: [the library](../reference/library/README.md), [script services](../script-services.md), [writing a service](../../development/services.md).
