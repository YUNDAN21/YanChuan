pub mod test_dir;

use std::ffi::{CStr, c_char, c_void};
use std::ptr;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender};

use lc_asr_native::NativeBinding;
use lc_asr_native::native_binding::{NativeFunctions, OpenParams};
use parking_lot::{Mutex, MutexGuard};

type Handle = *mut c_void;
type InferenceGate = (Sender<()>, Arc<Mutex<Receiver<()>>>);

pub const SESSION: usize = 21;
pub const RESULT: usize = 34;

static ISOLATION: Mutex<()> = Mutex::new(());
pub static STATE: Mutex<State> = Mutex::new(State::new());

#[derive(Debug, PartialEq)]
pub enum Call {
    Register,
    Device(String),
    Open {
        model: String,
        backend: String,
        params: OpenParams,
    },
    Tokens(usize, i32),
    Context(usize, String),
    Inference {
        session: usize,
        samples: Vec<f32>,
        language: Option<String>,
    },
    Free(usize),
    Close(usize),
}

#[derive(Clone, Copy)]
pub struct Device {
    pub name: &'static CStr,
    pub description: &'static CStr,
    pub kind: i32,
}

pub const CPU: Device = Device {
    name: c"CPU",
    description: c"CPU",
    kind: 0,
};
pub const INTEGRATED: Device = Device {
    name: c"Vulkan0",
    description: c"Integrated GPU",
    kind: 2,
};
pub const DISCRETE: Device = Device {
    name: c"Vulkan1",
    description: c"Discrete GPU",
    kind: 1,
};
pub const SECOND_DISCRETE: Device = Device {
    name: c"Vulkan2",
    description: c"Second discrete GPU",
    kind: 1,
};
pub const TENTH_DISCRETE: Device = Device {
    name: c"Vulkan10",
    description: c"Tenth discrete GPU",
    kind: 1,
};

pub struct State {
    pub calls: Vec<Call>,
    pub devices: Vec<Device>,
    pub vulkan_devices: &'static [Device],
    pub abi_version: i32,
    pub params_size: i32,
    pub version: &'static CStr,
    pub actual_device: Option<&'static CStr>,
    pub fail_open: bool,
    pub fail_tokens: Option<i32>,
    pub fail_context: bool,
    pub null_result: bool,
    pub segments: Vec<&'static CStr>,
    pub language: &'static CStr,
    pub inference_gate: Option<InferenceGate>,
    selected: String,
}

impl State {
    const fn new() -> Self {
        Self {
            calls: Vec::new(),
            devices: Vec::new(),
            vulkan_devices: &[INTEGRATED, DISCRETE],
            abi_version: 1,
            params_size: 48,
            version: c"0.8.45",
            actual_device: None,
            fail_open: false,
            fail_tokens: None,
            fail_context: false,
            null_result: false,
            segments: Vec::new(),
            language: c"Japanese",
            inference_gate: None,
            selected: String::new(),
        }
    }
}

pub fn setup() -> MutexGuard<'static, ()> {
    let isolation = ISOLATION.lock();
    let mut state = STATE.lock();
    *state = State::new();
    state.devices.push(CPU);
    state.segments.push(c"\xe6\x97\xa5\xe6\x9c\xac\xe8\xaa\x9e");
    isolation
}

pub fn binding() -> NativeBinding {
    // SAFETY: The stubs use the pinned ABI, return static C strings, and keep
    // test state synchronized. The session and result handles are only tokens.
    unsafe { NativeBinding::from_functions(FUNCTIONS, Some(vulkan_registry)) }.unwrap()
}

unsafe extern "C" fn abi_version() -> i32 {
    STATE.lock().abi_version
}

unsafe extern "C" fn params_size() -> i32 {
    STATE.lock().params_size
}

unsafe extern "C" fn version() -> *const c_char {
    STATE.lock().version.as_ptr()
}

unsafe extern "C" fn select_backend(name: *const c_char) {
    // SAFETY: The binding passes a NUL-terminated backend name.
    let name = unsafe { CStr::from_ptr(name) }
        .to_string_lossy()
        .into_owned();
    let mut state = STATE.lock();
    state.selected.clone_from(&name);
    state.calls.push(Call::Device(name));
}

unsafe extern "C" fn open(
    model: *const c_char,
    backend: *const c_char,
    params: *const OpenParams,
) -> Handle {
    let mut state = STATE.lock();
    // SAFETY: The binding supplies valid C strings and a live OpenParams.
    state.calls.push(unsafe {
        Call::Open {
            model: CStr::from_ptr(model).to_string_lossy().into_owned(),
            backend: CStr::from_ptr(backend).to_string_lossy().into_owned(),
            params: *params,
        }
    });
    if state.fail_open {
        ptr::null_mut()
    } else {
        ptr::without_provenance_mut(SESSION)
    }
}

unsafe extern "C" fn close(session: Handle) {
    STATE.lock().calls.push(Call::Close(session.addr()));
}

unsafe extern "C" fn tokens(session: Handle, count: i32) -> i32 {
    let mut state = STATE.lock();
    state.calls.push(Call::Tokens(session.addr(), count));
    -i32::from(state.fail_tokens == Some(count))
}

unsafe extern "C" fn unused_int(_: Handle, _: i32) -> i32 {
    0
}

unsafe extern "C" fn unused_temperature(_: Handle, _: f32, _: u64) -> i32 {
    0
}

unsafe extern "C" fn set_context(session: Handle, context: *const c_char) -> i32 {
    // SAFETY: Context is a live NUL-terminated string for the call.
    let context = unsafe { CStr::from_ptr(context) }
        .to_string_lossy()
        .into_owned();
    let mut state = STATE.lock();
    state.calls.push(Call::Context(session.addr(), context));
    -i32::from(state.fail_context)
}

unsafe extern "C" fn actual_device(_: Handle) -> *const c_char {
    let state = STATE.lock();
    let name = state.actual_device.or_else(|| {
        state.devices.iter().find_map(|device| {
            device
                .name
                .to_bytes()
                .eq_ignore_ascii_case(state.selected.as_bytes())
                .then_some(device.name)
        })
    });
    name.unwrap_or(c"").as_ptr()
}

unsafe extern "C" fn detected_language(_: Handle) -> *const c_char {
    STATE.lock().language.as_ptr()
}

unsafe extern "C" fn recognize(
    session: Handle,
    samples: *const f32,
    count: i32,
    language: *const c_char,
) -> Handle {
    // SAFETY: The binding supplies count contiguous samples and either NULL
    // or a readable, NUL-terminated language hint.
    let (samples, language) = unsafe {
        let samples = std::slice::from_raw_parts(samples, count as usize).to_vec();
        let language =
            (!language.is_null()).then(|| CStr::from_ptr(language).to_string_lossy().into_owned());
        (samples, language)
    };
    let (gate, null_result) = {
        let mut state = STATE.lock();
        state.calls.push(Call::Inference {
            session: session.addr(),
            samples,
            language,
        });
        (state.inference_gate.clone(), state.null_result)
    };
    if let Some((entered, release)) = gate {
        let _ = entered.send(());
        let _ = release.lock().recv();
    }
    if null_result {
        ptr::null_mut()
    } else {
        ptr::without_provenance_mut(RESULT)
    }
}

unsafe extern "C" fn segments(_: Handle) -> i32 {
    STATE.lock().segments.len() as i32
}

unsafe extern "C" fn segment(_: Handle, index: i32) -> *const c_char {
    STATE
        .lock()
        .segments
        .get(index as usize)
        .map_or(ptr::null(), |text| text.as_ptr())
}

unsafe extern "C" fn free(result: Handle) {
    STATE.lock().calls.push(Call::Free(result.addr()));
}

pub unsafe extern "C" fn vulkan_registry() -> Handle {
    ptr::without_provenance_mut(42)
}

unsafe extern "C" fn register(_: Handle) {
    let mut state = STATE.lock();
    state.calls.push(Call::Register);
    let devices = state.vulkan_devices;
    state.devices.extend_from_slice(devices);
}

unsafe extern "C" fn device_count() -> usize {
    STATE.lock().devices.len()
}

unsafe extern "C" fn device(index: usize) -> Handle {
    ptr::without_provenance_mut(index + 1)
}

unsafe extern "C" fn device_name(device: Handle) -> *const c_char {
    STATE
        .lock()
        .devices
        .get(device.addr() - 1)
        .map_or(ptr::null(), |d| d.name.as_ptr())
}

unsafe extern "C" fn device_description(device: Handle) -> *const c_char {
    STATE
        .lock()
        .devices
        .get(device.addr() - 1)
        .map_or(ptr::null(), |d| d.description.as_ptr())
}

unsafe extern "C" fn device_type(device: Handle) -> i32 {
    STATE
        .lock()
        .devices
        .get(device.addr() - 1)
        .map_or(-1, |d| d.kind)
}

pub const FUNCTIONS: NativeFunctions = NativeFunctions {
    lc_qwen_abi_version: abi_version,
    lc_qwen_open_params_size: params_size,
    lc_qwen_set_greedy: tokens,
    whisper_version: version,
    crispasr_set_gpu_backend: select_backend,
    crispasr_session_open_with_params: open,
    crispasr_session_close: close,
    crispasr_session_set_max_new_tokens: unused_int,
    crispasr_session_set_temperature: unused_temperature,
    crispasr_session_set_beam_size: unused_int,
    crispasr_session_set_best_of: unused_int,
    lc_qwen_set_context: set_context,
    lc_qwen_device: actual_device,
    lc_qwen_language: detected_language,
    crispasr_session_transcribe_lang: recognize,
    crispasr_session_result_n_segments: segments,
    crispasr_session_result_segment_text: segment,
    crispasr_session_result_free: free,
    ggml_backend_register: register,
    ggml_backend_dev_count: device_count,
    ggml_backend_dev_get: device,
    ggml_backend_dev_name: device_name,
    ggml_backend_dev_description: device_description,
    ggml_backend_dev_type: device_type,
};
