#![allow(non_camel_case_types)]

use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::ptr;
use std::rc::Rc;
use windows::core::{s, PCWSTR};
use windows::Win32::Foundation::{FreeLibrary, HMODULE};
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_DEFAULT_DIRS,
    LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR,
};

// 已按官方 Microsoft.ML.OnnxRuntime 1.22.0 `onnxruntime_c_api.h` 逐槽核验：
// 以下常量与函数槽位 0..=118 属于 ORT v10+ 冻结稳定 ABI，兼容 1.10..=1.32+。
const ONNX_TENSOR_ELEMENT_DATA_TYPE_FLOAT: c_int = 1;
const ORT_LOGGING_LEVEL_ERROR: c_int = 3;
const ORT_ENABLE_ALL: c_int = 99;
const ORT_ARENA_ALLOCATOR: c_int = 1;
const ORT_MEM_TYPE_DEFAULT: c_int = 0;

const SLOT_GET_ERROR_MESSAGE: usize = 2;
const SLOT_CREATE_ENV: usize = 3;
const SLOT_CREATE_SESSION: usize = 7;
const SLOT_RUN: usize = 9;
const SLOT_CREATE_SESSION_OPTIONS: usize = 10;
const SLOT_SET_GRAPH_OPT_LEVEL: usize = 23;
const SLOT_SET_INTRA_OP_THREADS: usize = 24;
const SLOT_SET_INTER_OP_THREADS: usize = 25;
const SLOT_SESSION_GET_INPUT_NAME: usize = 36;
const SLOT_SESSION_GET_OUTPUT_NAME: usize = 37;
const SLOT_CREATE_TENSOR_WITH_DATA: usize = 49;
const SLOT_GET_TENSOR_MUTABLE_DATA: usize = 51;
const SLOT_GET_TENSOR_ELEMENT_TYPE: usize = 60;
const SLOT_GET_DIMENSIONS_COUNT: usize = 61;
const SLOT_GET_DIMENSIONS: usize = 62;
const SLOT_GET_TENSOR_SHAPE_ELEMENT_COUNT: usize = 64;
const SLOT_GET_TENSOR_TYPE_AND_SHAPE: usize = 65;
const SLOT_CREATE_CPU_MEMORY_INFO: usize = 69;
const SLOT_ALLOCATOR_FREE: usize = 76;
const SLOT_GET_ALLOCATOR_DEFAULT: usize = 78;
const SLOT_RELEASE_ENV: usize = 92;
const SLOT_RELEASE_STATUS: usize = 93;
const SLOT_RELEASE_MEMORY_INFO: usize = 94;
const SLOT_RELEASE_SESSION: usize = 95;
const SLOT_RELEASE_VALUE: usize = 96;
const SLOT_RELEASE_TENSOR_TYPE_AND_SHAPE_INFO: usize = 99;
const SLOT_RELEASE_SESSION_OPTIONS: usize = 100;
const SLOT_SESSION_GET_MODEL_METADATA: usize = 111;
const SLOT_METADATA_LOOKUP_CUSTOM_MAP: usize = 116;
const SLOT_RELEASE_MODEL_METADATA: usize = 118;

#[repr(C)]
struct OrtApiBase {
    get_api: extern "system" fn(version: u32) -> *const *const c_void,
    get_version_string: extern "system" fn() -> *const c_char,
}

type FnOrtGetApiBase = extern "system" fn() -> *const OrtApiBase;
type OrtStatus = c_void;
type OrtEnv = c_void;
type OrtSession = c_void;
type OrtSessionOptions = c_void;
type OrtMemoryInfo = c_void;
type OrtValue = c_void;
type OrtAllocator = c_void;
type OrtTensorTypeAndShapeInfo = c_void;
type OrtModelMetadata = c_void;

struct ApiTable {
    vtable: *const *const c_void,
}

impl ApiTable {
    /// 判空后再转函数指针，避免 NULL 槽位引发 Rust 非空函数指针 UB
    unsafe fn slot<T: Copy>(&self, index: usize) -> Result<T, String> {
        let ptr = *self.vtable.add(index);
        if ptr.is_null() {
            return Err(format!("ORT API 槽位 {index} 为空指针"));
        }
        Ok(std::mem::transmute_copy(&ptr))
    }

    unsafe fn check(&self, status: *mut OrtStatus, ctx: &str) -> Result<(), String> {
        if status.is_null() {
            return Ok(());
        }
        let msg = if let Ok(get_msg) =
            self.slot::<extern "system" fn(*const OrtStatus) -> *const c_char>(SLOT_GET_ERROR_MESSAGE)
        {
            let msg_ptr = get_msg(status);
            if msg_ptr.is_null() {
                "未知 ORT 错误".to_string()
            } else {
                CStr::from_ptr(msg_ptr).to_string_lossy().into_owned()
            }
        } else {
            "未知 ORT 错误".to_string()
        };
        if let Ok(release) = self.slot::<extern "system" fn(*mut OrtStatus)>(SLOT_RELEASE_STATUS) {
            release(status);
        }
        Err(format!("{ctx}: {msg}"))
    }
}

/// 动态加载的 ONNX Runtime 环境（由 `Rc<OrtRuntime>` 管理生命周期，确保先释放所有 Session 再释放 Runtime 与 DLL）
pub struct OrtRuntime {
    module: HMODULE,
    api: ApiTable,
    env: *mut OrtEnv,
    mem_info: *mut OrtMemoryInfo,
    allocator: *mut OrtAllocator,
    version: String,
}

impl OrtRuntime {
    /// 从绝对路径安全加载 `onnxruntime.dll`（禁用当前目录搜索，防 DLL 劫持）
    pub fn load(dll_path: &Path) -> Result<Rc<Self>, String> {
        let abs = dll_path
            .canonicalize()
            .unwrap_or_else(|_| dll_path.to_path_buf());
        if !abs.is_file() {
            return Err(format!("未找到 onnxruntime.dll：{}", abs.display()));
        }
        let wide: Vec<u16> = abs.as_os_str().encode_wide().chain(Some(0)).collect();
        unsafe {
            let module = LoadLibraryExW(
                PCWSTR(wide.as_ptr()),
                None,
                LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS,
            )
            .map_err(|e| format!("加载 onnxruntime.dll 失败（若缺少 VC++ 运行库请安装或回退系统原生 OCR）: {e}"))?;

            let Some(sym) = GetProcAddress(module, s!("OrtGetApiBase")) else {
                let _ = FreeLibrary(module);
                return Err("onnxruntime.dll 缺少 OrtGetApiBase 导出符号".into());
            };
            let get_base: FnOrtGetApiBase = std::mem::transmute(sym);
            let base = get_base();
            if base.is_null() {
                let _ = FreeLibrary(module);
                return Err("OrtGetApiBase 返回空指针".into());
            }

            let ver_ptr = ((*base).get_version_string)();
            let version = if ver_ptr.is_null() {
                "unknown".to_string()
            } else {
                CStr::from_ptr(ver_ptr).to_string_lossy().into_owned()
            };

            // 最低要求 ORT API v10（>= 1.10，确保槽位 0..=118 全部存在，不回退到缺少 metadata 的 v1）
            let vtable = ((*base).get_api)(17);
            let vtable = if vtable.is_null() {
                ((*base).get_api)(10)
            } else {
                vtable
            };
            if vtable.is_null() {
                let _ = FreeLibrary(module);
                return Err(format!("onnxruntime.dll 版本过旧（{version}），需 >= 1.10"));
            }

            let api = ApiTable { vtable };
            let create_env: extern "system" fn(c_int, *const c_char, *mut *mut OrtEnv) -> *mut OrtStatus =
                match api.slot(SLOT_CREATE_ENV) {
                    Ok(f) => f,
                    Err(e) => {
                        let _ = FreeLibrary(module);
                        return Err(e);
                    }
                };
            let mut env = ptr::null_mut();
            let log_id = CString::new("litepaste-ocr").unwrap();
            if let Err(e) = api.check(
                create_env(ORT_LOGGING_LEVEL_ERROR, log_id.as_ptr(), &mut env),
                "CreateEnv",
            ) {
                let _ = FreeLibrary(module);
                return Err(e);
            }

            let create_mem: extern "system" fn(c_int, c_int, *mut *mut OrtMemoryInfo) -> *mut OrtStatus =
                match api.slot(SLOT_CREATE_CPU_MEMORY_INFO) {
                    Ok(f) => f,
                    Err(e) => {
                        if let Ok(rel_env) = api.slot::<extern "system" fn(*mut OrtEnv)>(SLOT_RELEASE_ENV) {
                            rel_env(env);
                        }
                        let _ = FreeLibrary(module);
                        return Err(e);
                    }
                };
            let mut mem_info = ptr::null_mut();
            if let Err(e) = api.check(
                create_mem(ORT_ARENA_ALLOCATOR, ORT_MEM_TYPE_DEFAULT, &mut mem_info),
                "CreateCpuMemoryInfo",
            ) {
                if let Ok(rel_env) = api.slot::<extern "system" fn(*mut OrtEnv)>(SLOT_RELEASE_ENV) {
                    rel_env(env);
                }
                let _ = FreeLibrary(module);
                return Err(e);
            }

            let get_alloc: extern "system" fn(*mut *mut OrtAllocator) -> *mut OrtStatus =
                match api.slot(SLOT_GET_ALLOCATOR_DEFAULT) {
                    Ok(f) => f,
                    Err(e) => {
                        if let Ok(rel_mem) = api.slot::<extern "system" fn(*mut OrtMemoryInfo)>(SLOT_RELEASE_MEMORY_INFO) {
                            rel_mem(mem_info);
                        }
                        if let Ok(rel_env) = api.slot::<extern "system" fn(*mut OrtEnv)>(SLOT_RELEASE_ENV) {
                            rel_env(env);
                        }
                        let _ = FreeLibrary(module);
                        return Err(e);
                    }
                };
            let mut allocator = ptr::null_mut();
            if let Err(e) = api.check(get_alloc(&mut allocator), "GetAllocatorWithDefaultOptions") {
                if let Ok(rel_mem) = api.slot::<extern "system" fn(*mut OrtMemoryInfo)>(SLOT_RELEASE_MEMORY_INFO) {
                    rel_mem(mem_info);
                }
                if let Ok(rel_env) = api.slot::<extern "system" fn(*mut OrtEnv)>(SLOT_RELEASE_ENV) {
                    rel_env(env);
                }
                let _ = FreeLibrary(module);
                return Err(e);
            }

            Ok(Rc::new(Self {
                module,
                api,
                env,
                mem_info,
                allocator,
                version,
            }))
        }
    }

    pub fn version(&self) -> &str {
        &self.version
    }

    pub fn create_session(
        self: &Rc<Self>,
        model_path: &Path,
        intra_threads: i32,
    ) -> Result<OrtSessionWrap, String> {
        if !model_path.is_file() {
            return Err(format!("模型文件不存在：{}", model_path.display()));
        }
        unsafe {
            let create_opts: extern "system" fn(*mut *mut OrtSessionOptions) -> *mut OrtStatus =
                self.api.slot(SLOT_CREATE_SESSION_OPTIONS)?;
            let release_opts: extern "system" fn(*mut OrtSessionOptions) =
                self.api.slot(SLOT_RELEASE_SESSION_OPTIONS)?;
            let set_opt: extern "system" fn(*mut OrtSessionOptions, c_int) -> *mut OrtStatus =
                self.api.slot(SLOT_SET_GRAPH_OPT_LEVEL)?;
            let set_intra: extern "system" fn(*mut OrtSessionOptions, c_int) -> *mut OrtStatus =
                self.api.slot(SLOT_SET_INTRA_OP_THREADS)?;
            let set_inter: extern "system" fn(*mut OrtSessionOptions, c_int) -> *mut OrtStatus =
                self.api.slot(SLOT_SET_INTER_OP_THREADS)?;
            let create_sess: extern "system" fn(
                *const OrtEnv,
                *const u16,
                *const OrtSessionOptions,
                *mut *mut OrtSession,
            ) -> *mut OrtStatus = self.api.slot(SLOT_CREATE_SESSION)?;

            let mut opts = ptr::null_mut();
            self.api.check(create_opts(&mut opts), "CreateSessionOptions")?;

            let setup = (|| -> Result<*mut OrtSession, String> {
                self.api
                    .check(set_opt(opts, ORT_ENABLE_ALL), "SetSessionGraphOptimizationLevel")?;
                self.api
                    .check(set_intra(opts, intra_threads.max(1)), "SetIntraOpNumThreads")?;
                self.api.check(set_inter(opts, 1), "SetInterOpNumThreads")?;

                let wide: Vec<u16> = model_path.as_os_str().encode_wide().chain(Some(0)).collect();
                let mut session = ptr::null_mut();
                self.api.check(
                    create_sess(self.env, wide.as_ptr(), opts, &mut session),
                    "CreateSession",
                )?;
                if session.is_null() {
                    return Err("CreateSession 返回空句柄".into());
                }
                Ok(session)
            })();
            release_opts(opts);
            let session = setup?;

            // 立即装入 RAII 包装再查询 I/O 名称，确保任何失败路径都能释放 OrtSession
            let mut wrap = OrtSessionWrap {
                rt: Rc::clone(self),
                session,
                input_name: CString::default(),
                output_name: CString::default(),
            };
            wrap.input_name = self.query_io_name(wrap.session, true)?;
            wrap.output_name = self.query_io_name(wrap.session, false)?;
            Ok(wrap)
        }
    }

    unsafe fn query_io_name(&self, session: *const OrtSession, is_input: bool) -> Result<CString, String> {
        let get_name: extern "system" fn(
            *const OrtSession,
            usize,
            *mut OrtAllocator,
            *mut *mut c_char,
        ) -> *mut OrtStatus = self.api.slot(if is_input {
            SLOT_SESSION_GET_INPUT_NAME
        } else {
            SLOT_SESSION_GET_OUTPUT_NAME
        })?;
        let free_alloc: extern "system" fn(*mut OrtAllocator, *mut c_void) -> *mut OrtStatus =
            self.api.slot(SLOT_ALLOCATOR_FREE)?;

        let mut raw_ptr = ptr::null_mut();
        self.api
            .check(get_name(session, 0, self.allocator, &mut raw_ptr), "SessionGetName")?;
        if raw_ptr.is_null() {
            return Err("SessionGetName 返回空名称指针".into());
        }
        let name = CStr::from_ptr(raw_ptr).to_owned();
        let _ = self
            .api
            .check(free_alloc(self.allocator, raw_ptr.cast()), "AllocatorFree");
        Ok(name)
    }
}

impl Drop for OrtRuntime {
    fn drop(&mut self) {
        unsafe {
            if let Ok(rel_mem) = self.api.slot::<extern "system" fn(*mut OrtMemoryInfo)>(SLOT_RELEASE_MEMORY_INFO) {
                if !self.mem_info.is_null() {
                    rel_mem(self.mem_info);
                }
            }
            if let Ok(rel_env) = self.api.slot::<extern "system" fn(*mut OrtEnv)>(SLOT_RELEASE_ENV) {
                if !self.env.is_null() {
                    rel_env(self.env);
                }
            }
            if !self.module.0.is_null() {
                let _ = FreeLibrary(self.module);
            }
        }
    }
}

pub struct OrtSessionWrap {
    rt: Rc<OrtRuntime>,
    session: *mut OrtSession,
    input_name: CString,
    output_name: CString,
}

impl OrtSessionWrap {
    /// 读取模型内置自定义元数据（如 RapidOCR 某些导出的 `"character"` 字典）
    pub fn custom_metadata(&self, key: &str) -> Option<String> {
        let key_c = CString::new(key).ok()?;
        unsafe {
            let get_meta: extern "system" fn(*const OrtSession, *mut *mut OrtModelMetadata) -> *mut OrtStatus =
                self.rt.api.slot(SLOT_SESSION_GET_MODEL_METADATA).ok()?;
            let lookup: extern "system" fn(
                *const OrtModelMetadata,
                *mut OrtAllocator,
                *const c_char,
                *mut *mut c_char,
            ) -> *mut OrtStatus = self.rt.api.slot(SLOT_METADATA_LOOKUP_CUSTOM_MAP).ok()?;
            let free_alloc: extern "system" fn(*mut OrtAllocator, *mut c_void) -> *mut OrtStatus =
                self.rt.api.slot(SLOT_ALLOCATOR_FREE).ok()?;
            let rel_meta: extern "system" fn(*mut OrtModelMetadata) =
                self.rt.api.slot(SLOT_RELEASE_MODEL_METADATA).ok()?;

            let mut meta = ptr::null_mut();
            if self
                .rt
                .api
                .check(get_meta(self.session, &mut meta), "SessionGetModelMetadata")
                .is_err()
                || meta.is_null()
            {
                return None;
            }
            let mut val_ptr = ptr::null_mut();
            let ok = self
                .rt
                .api
                .check(
                    lookup(meta, self.rt.allocator, key_c.as_ptr(), &mut val_ptr),
                    "LookupMetadata",
                )
                .is_ok();
            let result = if ok && !val_ptr.is_null() {
                let s = CStr::from_ptr(val_ptr).to_string_lossy().into_owned();
                let _ = self
                    .rt
                    .api
                    .check(free_alloc(self.rt.allocator, val_ptr.cast()), "AllocatorFree");
                Some(s)
            } else {
                None
            };
            rel_meta(meta);
            result
        }
    }

    /// 执行单输入单输出 `f32` 张量推理，返回 `(输出维度, 扁平输出数据)`
    pub fn run_f32(&self, input: &mut [f32], shape: &[i64]) -> Result<(Vec<i64>, Vec<f32>), String> {
        unsafe {
            let create_tensor: extern "system" fn(
                *const OrtMemoryInfo,
                *mut c_void,
                usize,
                *const i64,
                usize,
                c_int,
                *mut *mut OrtValue,
            ) -> *mut OrtStatus = self.rt.api.slot(SLOT_CREATE_TENSOR_WITH_DATA)?;
            let run: extern "system" fn(
                *mut OrtSession,
                *const c_void,
                *const *const c_char,
                *const *const OrtValue,
                usize,
                *const *const c_char,
                usize,
                *mut *mut OrtValue,
            ) -> *mut OrtStatus = self.rt.api.slot(SLOT_RUN)?;
            let rel_val: extern "system" fn(*mut OrtValue) = self.rt.api.slot(SLOT_RELEASE_VALUE)?;

            let mut in_val = ptr::null_mut();
            self.rt.api.check(
                create_tensor(
                    self.rt.mem_info,
                    input.as_mut_ptr().cast(),
                    std::mem::size_of_val(input),
                    shape.as_ptr(),
                    shape.len(),
                    ONNX_TENSOR_ELEMENT_DATA_TYPE_FLOAT,
                    &mut in_val,
                ),
                "CreateTensorWithDataAsOrtValue",
            )?;

            let in_names = [self.input_name.as_ptr()];
            let in_vals = [in_val as *const OrtValue];
            let out_names = [self.output_name.as_ptr()];
            let mut out_val = ptr::null_mut();

            let run_res = self.rt.api.check(
                run(
                    self.session,
                    ptr::null(),
                    in_names.as_ptr(),
                    in_vals.as_ptr(),
                    1,
                    out_names.as_ptr(),
                    1,
                    &mut out_val,
                ),
                "Run",
            );
            rel_val(in_val);
            run_res?;
            if out_val.is_null() {
                return Err("ORT Run 返回空输出张量".into());
            }

            let read_res = self.read_output_f32(out_val);
            rel_val(out_val);
            read_res
        }
    }

    unsafe fn read_output_f32(&self, out_val: *mut OrtValue) -> Result<(Vec<i64>, Vec<f32>), String> {
        let get_info: extern "system" fn(*const OrtValue, *mut *mut OrtTensorTypeAndShapeInfo) -> *mut OrtStatus =
            self.rt.api.slot(SLOT_GET_TENSOR_TYPE_AND_SHAPE)?;
        let get_elem_type: extern "system" fn(*const OrtTensorTypeAndShapeInfo, *mut c_int) -> *mut OrtStatus =
            self.rt.api.slot(SLOT_GET_TENSOR_ELEMENT_TYPE)?;
        let get_dims_count: extern "system" fn(*const OrtTensorTypeAndShapeInfo, *mut usize) -> *mut OrtStatus =
            self.rt.api.slot(SLOT_GET_DIMENSIONS_COUNT)?;
        let get_dims: extern "system" fn(*const OrtTensorTypeAndShapeInfo, *mut i64, usize) -> *mut OrtStatus =
            self.rt.api.slot(SLOT_GET_DIMENSIONS)?;
        let get_elem_count: extern "system" fn(*const OrtTensorTypeAndShapeInfo, *mut usize) -> *mut OrtStatus =
            self.rt.api.slot(SLOT_GET_TENSOR_SHAPE_ELEMENT_COUNT)?;
        let get_data: extern "system" fn(*mut OrtValue, *mut *mut c_void) -> *mut OrtStatus =
            self.rt.api.slot(SLOT_GET_TENSOR_MUTABLE_DATA)?;
        let rel_info: extern "system" fn(*mut OrtTensorTypeAndShapeInfo) =
            self.rt.api.slot(SLOT_RELEASE_TENSOR_TYPE_AND_SHAPE_INFO)?;

        let mut info = ptr::null_mut();
        self.rt
            .api
            .check(get_info(out_val, &mut info), "GetTensorTypeAndShape")?;
        if info.is_null() {
            return Err("GetTensorTypeAndShape 返回空指针".into());
        }

        let result = (|| -> Result<(Vec<i64>, Vec<f32>), String> {
            let mut elem_type = 0 as c_int;
            self.rt
                .api
                .check(get_elem_type(info, &mut elem_type), "GetTensorElementType")?;
            if elem_type != ONNX_TENSOR_ELEMENT_DATA_TYPE_FLOAT {
                return Err(format!(
                    "模型输出张量类型不兼容（期望 float32=1，实际={elem_type}），请使用 FP32 ONNX 模型"
                ));
            }
            let mut rank = 0usize;
            self.rt
                .api
                .check(get_dims_count(info, &mut rank), "GetDimensionsCount")?;
            let mut dims = vec![0i64; rank];
            self.rt
                .api
                .check(get_dims(info, dims.as_mut_ptr(), rank), "GetDimensions")?;
            let mut elem_count = 0usize;
            self.rt
                .api
                .check(get_elem_count(info, &mut elem_count), "GetTensorShapeElementCount")?;
            let mut data_ptr = ptr::null_mut();
            self.rt
                .api
                .check(get_data(out_val, &mut data_ptr), "GetTensorMutableData")?;
            if elem_count == 0 {
                return Ok((dims, Vec::new()));
            }
            if data_ptr.is_null() {
                return Err("ORT 输出张量指针为空".into());
            }
            if !(data_ptr as usize).is_multiple_of(std::mem::align_of::<f32>()) {
                return Err("ORT 输出张量指针未按 f32 对齐".into());
            }
            let slice = std::slice::from_raw_parts(data_ptr as *const f32, elem_count);
            Ok((dims, slice.to_vec()))
        })();
        rel_info(info);
        result
    }
}

impl Drop for OrtSessionWrap {
    fn drop(&mut self) {
        unsafe {
            if let Ok(rel_sess) = self.rt.api.slot::<extern "system" fn(*mut OrtSession)>(SLOT_RELEASE_SESSION) {
                if !self.session.is_null() {
                    rel_sess(self.session);
                }
            }
        }
    }
}
