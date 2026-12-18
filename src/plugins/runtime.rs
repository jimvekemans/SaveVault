//! Running a plugin's WebAssembly module in a sandbox (wasmi): the host half of the ABI in
//! `docs/PLUGINS.md`, section 4.
//!
//! A module can only compute, and reach SaveVault through the one import `sv_call`, answered by
//! a [`PluginHost`]. Memory is capped, every call into the module gets a fuel budget, and a
//! module that traps, runs out or answers nonsense gets an error instead of taking the app down.

use savevault_plugin_api::{
    Event, Node, RenderInput, Reply, Request, SUPPORTED_APIS, pack, unpack,
};
use wasmi::{
    Caller, Config, Engine, Extern, Linker, Memory, Module as WasmModule, Store,
    StoreLimits, StoreLimitsBuilder, TrapCode, TypedFunc,
};

/// The most memory a module may have.
pub const MEMORY_LIMIT: usize = 64 * 1024 * 1024;
/// Fuel for one call into a module: roughly a second of work for wasmi.
pub const FUEL_PER_CALL: u64 = 300_000_000;
/// The largest tree, request or event a module may hand over.
pub const MAX_MESSAGE_BYTES: u32 = 1024 * 1024;
/// The largest reply SaveVault writes into a module (a whole save file, base64).
const MAX_REPLY_BYTES: usize = 96 * 1024 * 1024;

/// What a module may ask of SaveVault. The app's answer checks the plugin's permissions
/// ([`super::host::AppHost`]); tests answer with a fake.
pub trait PluginHost: Send {
    fn call(&mut self, request: Request) -> Reply;
}

#[derive(Debug, thiserror::Error)]
pub enum RuntimeError {
    #[error("This is not a SaveVault plugin module: {0}")]
    Invalid(String),
    #[error("It is built for plugin API {0}, which this SaveVault does not run.")]
    Api(i32),
    #[error("It took too long and was stopped.")]
    OutOfFuel,
    #[error("It stopped with an error: {0}")]
    Trap(String),
    #[error("It answered with something SaveVault could not read: {0}")]
    Answer(String),
}

struct State {
    limits: StoreLimits,
    host: Box<dyn PluginHost>,
}

/// A loaded module.
pub struct Module {
    store: Store<State>,
    memory: Memory,
    alloc: TypedFunc<i32, i32>,
    free: TypedFunc<(i32, i32), ()>,
    render: TypedFunc<(i32, i32), i64>,
    event: TypedFunc<(i32, i32), ()>,
    fuel: u64,
}

impl std::fmt::Debug for Module {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Module(..)")
    }
}

fn trap(err: wasmi::Error) -> RuntimeError {
    match err.as_trap_code() {
        Some(TrapCode::OutOfFuel) => RuntimeError::OutOfFuel,
        _ => RuntimeError::Trap(err.to_string()),
    }
}

impl Module {
    /// Checks and starts the module in `bytes`, with `host` answering its calls.
    pub fn load(bytes: &[u8], host: Box<dyn PluginHost>) -> Result<Self, RuntimeError> {
        let mut config = Config::default();
        config.consume_fuel(true);
        let engine = Engine::new(&config);
        let module = WasmModule::new(&engine, bytes)
            .map_err(|e| RuntimeError::Invalid(e.to_string()))?;
        let limits = StoreLimitsBuilder::new()
            .memory_size(MEMORY_LIMIT)
            .instances(1)
            .build();
        let mut store = Store::new(&engine, State { limits, host });
        store.limiter(|state| &mut state.limits);
        store
            .set_fuel(FUEL_PER_CALL)
            .map_err(|e| RuntimeError::Invalid(e.to_string()))?;

        let mut linker = Linker::<State>::new(&engine);
        linker
            .func_wrap("savevault", "sv_call", answer_call)
            .map_err(|e| RuntimeError::Invalid(e.to_string()))?;
        let instance = linker
            .instantiate_and_start(&mut store, &module)
            .map_err(|e| RuntimeError::Invalid(e.to_string()))?;
        let export = |name: &str| RuntimeError::Invalid(format!("it has no {name}"));
        let memory = instance
            .get_memory(&store, "memory")
            .ok_or_else(|| export("memory"))?;
        let api = instance
            .get_typed_func::<(), i32>(&store, "sv_api")
            .map_err(|_| export("sv_api"))?
            .call(&mut store, ())
            .map_err(trap)?;
        if !u32::try_from(api).is_ok_and(|api| SUPPORTED_APIS.contains(&api)) {
            return Err(RuntimeError::Api(api));
        }
        Ok(Self {
            alloc: instance
                .get_typed_func(&store, "sv_alloc")
                .map_err(|_| export("sv_alloc"))?,
            free: instance
                .get_typed_func(&store, "sv_free")
                .map_err(|_| export("sv_free"))?,
            render: instance
                .get_typed_func(&store, "sv_render")
                .map_err(|_| export("sv_render"))?,
            event: instance
                .get_typed_func(&store, "sv_event")
                .map_err(|_| export("sv_event"))?,
            memory,
            store,
            fuel: FUEL_PER_CALL,
        })
    }

    /// Fuel for each later call instead of [`FUEL_PER_CALL`].
    pub fn fuel_per_call(mut self, fuel: u64) -> Self {
        self.fuel = fuel;
        self
    }

    /// One frame of the module's tab.
    pub fn render(&mut self, input: &RenderInput) -> Result<Node, RuntimeError> {
        let input = serde_json::to_vec(input)
            .map_err(|e| RuntimeError::Answer(e.to_string()))?;
        self.refuel()?;
        let (ptr, len) = self.write_input(&input)?;
        let packed = self
            .render
            .call(&mut self.store, (ptr, len))
            .map_err(trap)?;
        let tree = self.take_output(packed)?;
        serde_json::from_slice(&tree).map_err(|e| RuntimeError::Answer(e.to_string()))
    }

    /// Tells the module about `event`.
    pub fn event(&mut self, event: &Event) -> Result<(), RuntimeError> {
        let input = serde_json::to_vec(event)
            .map_err(|e| RuntimeError::Answer(e.to_string()))?;
        self.refuel()?;
        let (ptr, len) = self.write_input(&input)?;
        self.event.call(&mut self.store, (ptr, len)).map_err(trap)
    }

    fn refuel(&mut self) -> Result<(), RuntimeError> {
        self.store
            .set_fuel(self.fuel)
            .map_err(|e| RuntimeError::Trap(e.to_string()))
    }

    fn write_input(&mut self, bytes: &[u8]) -> Result<(i32, i32), RuntimeError> {
        let len = i32::try_from(bytes.len())
            .map_err(|_| RuntimeError::Answer("too big".into()))?;
        let ptr = self.alloc.call(&mut self.store, len).map_err(trap)?;
        self.memory
            .write(&mut self.store, ptr as u32 as usize, bytes)
            .map_err(|e| RuntimeError::Answer(e.to_string()))?;
        Ok((ptr, len))
    }

    fn take_output(&mut self, packed: i64) -> Result<Vec<u8>, RuntimeError> {
        let (ptr, len) = unpack(packed);
        if len > MAX_MESSAGE_BYTES {
            return Err(RuntimeError::Answer(format!("{len} bytes is too much")));
        }
        let mut out = vec![0u8; len as usize];
        self.memory
            .read(&self.store, ptr as usize, &mut out)
            .map_err(|e| RuntimeError::Answer(e.to_string()))?;
        self.free
            .call(&mut self.store, (ptr as i32, len as i32))
            .map_err(trap)?;
        Ok(out)
    }
}

/// `sv_call`: reads the request from the module's memory, lets the host answer it, and writes the
/// reply into memory the module allocates.
fn answer_call(
    mut caller: Caller<'_, State>,
    ptr: i32,
    len: i32,
) -> Result<i64, wasmi::Error> {
    let memory = match caller.get_export("memory") {
        Some(Extern::Memory(memory)) => memory,
        _ => return Err(wasmi::Error::new("the module has no memory")),
    };
    let len = u32::try_from(len).map_err(|_| wasmi::Error::new("negative length"))?;
    if len > MAX_MESSAGE_BYTES {
        return Err(wasmi::Error::new("the request is too large"));
    }
    let mut request = vec![0u8; len as usize];
    memory
        .read(&caller, ptr as u32 as usize, &mut request)
        .map_err(|e| wasmi::Error::new(e.to_string()))?;
    let reply = match serde_json::from_slice::<Request>(&request) {
        Ok(request) => caller.data_mut().host.call(request),
        Err(err) => {
            Reply::Error(format!("SaveVault could not read the request: {err}"))
        }
    };
    let mut reply = serde_json::to_vec(&reply).unwrap_or_default();
    if reply.len() > MAX_REPLY_BYTES {
        reply = serde_json::to_vec(&Reply::Error("the answer is too large".into()))
            .unwrap_or_default();
    }
    let alloc = caller
        .get_export("sv_alloc")
        .and_then(Extern::into_func)
        .ok_or_else(|| wasmi::Error::new("the module has no sv_alloc"))?
        .typed::<i32, i32>(&caller)?;
    let out = alloc.call(&mut caller, reply.len() as i32)?;
    memory
        .write(&mut caller, out as u32 as usize, &reply)
        .map_err(|e| wasmi::Error::new(e.to_string()))?;
    Ok(pack(out as u32, reply.len() as u32))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Echo;

    impl PluginHost for Echo {
        fn call(&mut self, request: Request) -> Reply {
            Reply::Ok(serde_json::to_value(request).unwrap())
        }
    }

    /// A module with SaveVault's exports whose `sv_render` runs `body` and returns the string
    /// at offset 1024.
    fn module(api: i32, body: &str, tree: &str) -> Vec<u8> {
        let escaped = tree.replace('"', "\\\"");
        wat::parse_str(format!(
            r#"(module
                (import "savevault" "sv_call" (func $call (param i32 i32) (result i64)))
                (memory (export "memory") 2)
                (data (i32.const 1024) "{escaped}")
                (global $next (mut i32) (i32.const 4096))
                (func (export "sv_api") (result i32) (i32.const {api}))
                (func (export "sv_alloc") (param $len i32) (result i32)
                    (local $at i32)
                    (local.set $at (global.get $next))
                    (global.set $next (i32.add (global.get $next) (local.get $len)))
                    (local.get $at))
                (func (export "sv_free") (param i32 i32))
                (func (export "sv_event") (param i32 i32))
                (func (export "sv_render") (param i32 i32) (result i64)
                    {body}
                    (i64.or
                        (i64.shl (i64.const 1024) (i64.const 32))
                        (i64.const {len}))))"#,
            len = tree.len()
        ))
        .unwrap()
    }

    const TREE: &str = r#"{"type":"Heading","text":"Hi"}"#;

    #[test]
    fn a_module_draws_its_tree() {
        let mut module = Module::load(&module(1, "", TREE), Box::new(Echo)).unwrap();

        let node = module.render(&RenderInput::default()).unwrap();

        assert_eq!(node, Node::Heading { text: "Hi".into() });
    }

    #[test]
    fn a_module_built_for_another_api_is_refused() {
        let err = Module::load(&module(99, "", TREE), Box::new(Echo)).unwrap_err();
        assert!(matches!(err, RuntimeError::Api(99)));
    }

    #[test]
    fn a_module_that_never_stops_is_stopped_and_can_draw_again() {
        let mut module = Module::load(
            &module(1, "(loop $forever (br $forever))", TREE),
            Box::new(Echo),
        )
        .unwrap()
        .fuel_per_call(1_000_000);

        let err = module.render(&RenderInput::default()).unwrap_err();
        assert!(matches!(err, RuntimeError::OutOfFuel), "{err}");
        // Each call gets its budget afresh, so one bad frame does not starve the next.
        let err = module.render(&RenderInput::default()).unwrap_err();
        assert!(matches!(err, RuntimeError::OutOfFuel), "{err}");
    }

    #[test]
    fn a_module_that_asks_for_too_much_memory_does_not_get_it() {
        let grow = "(drop (memory.grow (i32.const 2000)))";
        let wasm = wat::parse_str(format!(
            r#"(module
                (memory (export "memory") 1)
                (func (export "sv_api") (result i32) (i32.const 1))
                (func (export "sv_alloc") (param i32) (result i32) (i32.const 0))
                (func (export "sv_free") (param i32 i32))
                (func (export "sv_event") (param i32 i32))
                (func (export "sv_render") (param i32 i32) (result i64)
                    (if (i32.ne (memory.grow (i32.const 2000)) (i32.const -1))
                        (then unreachable))
                    {grow}
                    (i64.const 0)))"#
        ))
        .unwrap();
        let mut module = Module::load(&wasm, Box::new(Echo)).unwrap();

        // 2000 pages are 125 MiB, over the limit: growing fails, so the module does not trap
        // and its empty answer is reported instead.
        let err = module.render(&RenderInput::default()).unwrap_err();

        assert!(matches!(err, RuntimeError::Answer(_)), "{err}");
    }

    #[test]
    fn a_module_without_the_exports_is_not_a_plugin() {
        let wasm = wat::parse_str("(module (memory (export \"memory\") 1))").unwrap();
        assert!(matches!(
            Module::load(&wasm, Box::new(Echo)),
            Err(RuntimeError::Invalid(_))
        ));
    }
}
