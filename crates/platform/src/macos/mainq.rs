//! 把闭包交给主线程的 libdispatch 主队列执行（主运行循环会处理它），供后台线程把结果交回主线程。
use std::ffi::c_void;

#[repr(C)]
struct Queue {
    _private: [u8; 0],
}

unsafe extern "C" {
    static _dispatch_main_q: Queue;
    fn dispatch_async_f(
        queue: *const Queue,
        context: *mut c_void,
        work: extern "C" fn(*mut c_void),
    );
    fn dispatch_time(when: u64, delta: i64) -> u64;
    fn dispatch_after_f(
        when: u64,
        queue: *const Queue,
        context: *mut c_void,
        work: extern "C" fn(*mut c_void),
    );
}

/// `dispatch_time` 的“现在”。
const DISPATCH_TIME_NOW: u64 = 0;

type Job = Box<dyn FnOnce() + Send>;

/// 主队列回调：`ctx` 为 `run` 用 `Box::into_raw` 交出的任务，取回所有权后执行一次。
extern "C" fn trampoline(ctx: *mut c_void) {
    // SAFETY: ctx 由 `run` 用 Box::into_raw 生成，只执行一次。
    let job = unsafe { Box::from_raw(ctx.cast::<Job>()) };
    job();
}

/// `ms` 毫秒后在主队列上执行一次 `f`。
pub(crate) fn after(ms: u64, f: impl FnOnce() + Send + 'static) {
    let job: Box<Job> = Box::new(Box::new(f));
    // SAFETY: 主队列为进程级全局对象；context 的所有权交给 trampoline；时间按纳秒计。
    unsafe {
        dispatch_after_f(
            dispatch_time(DISPATCH_TIME_NOW, (ms * 1_000_000) as i64),
            &raw const _dispatch_main_q,
            Box::into_raw(job).cast(),
            trampoline,
        )
    };
}

/// 在主队列上异步执行 `f`。
pub(crate) fn run(f: impl FnOnce() + Send + 'static) {
    let job: Box<Job> = Box::new(Box::new(f));
    // SAFETY: 主队列为进程级全局对象；context 的所有权交给 trampoline。
    unsafe {
        dispatch_async_f(
            &raw const _dispatch_main_q,
            Box::into_raw(job).cast(),
            trampoline,
        )
    };
}
