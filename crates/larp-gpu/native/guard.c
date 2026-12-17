#include <windows.h>

typedef struct larp_fault {
    unsigned long code;
    unsigned long long at;
    unsigned long long access;
    unsigned long long address;
} larp_fault;

typedef HRESULT(STDMETHODCALLTYPE *larp_create)(void *self, const void *desc, const GUID *riid, void **out);

int larp_amd_compiler_read(DWORD code, DWORD count, ULONG_PTR access, ULONG_PTR address, const void *at,
                           const void *compiler) {
    MEMORY_BASIC_INFORMATION memory;
    return code == EXCEPTION_ACCESS_VIOLATION && count >= 2 && access == 0 && address < 0x10000 &&
           compiler != NULL && VirtualQuery(at, &memory, sizeof(memory)) == sizeof(memory) &&
           memory.Type == MEM_IMAGE && memory.AllocationBase == compiler;
}

static int larp_guard_filter(const EXCEPTION_POINTERS *info, larp_fault *fault, int strict,
                             const void *compiler) {
    const EXCEPTION_RECORD *r = info->ExceptionRecord;
    if (strict && (r->NumberParameters < 2 ||
                   !larp_amd_compiler_read(r->ExceptionCode, r->NumberParameters, r->ExceptionInformation[0],
                                           r->ExceptionInformation[1], r->ExceptionAddress, compiler))) {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    switch (r->ExceptionCode) {
    case EXCEPTION_ACCESS_VIOLATION:
    case EXCEPTION_IN_PAGE_ERROR:
    case EXCEPTION_ILLEGAL_INSTRUCTION:
    case EXCEPTION_PRIV_INSTRUCTION:
    case EXCEPTION_INT_DIVIDE_BY_ZERO:
    case EXCEPTION_INT_OVERFLOW:
    case EXCEPTION_DATATYPE_MISALIGNMENT:
    case EXCEPTION_ARRAY_BOUNDS_EXCEEDED:
        break;
    default:
        return EXCEPTION_CONTINUE_SEARCH;
    }
    fault->code = r->ExceptionCode;
    fault->at = (unsigned long long)(ULONG_PTR)r->ExceptionAddress;
    if ((r->ExceptionCode == EXCEPTION_ACCESS_VIOLATION || r->ExceptionCode == EXCEPTION_IN_PAGE_ERROR) &&
        r->NumberParameters >= 2) {
        fault->access = r->ExceptionInformation[0];
        fault->address = r->ExceptionInformation[1];
    }
    return EXCEPTION_EXECUTE_HANDLER;
}

HRESULT larp_guarded_create(void *create, void *self, const void *desc, const GUID *riid, void **out,
                            larp_fault *fault, int strict) {
    const void *compiler = strict ? GetModuleHandleW(L"amdxc64.dll") : NULL;
    HRESULT result = E_FAIL;
    *out = NULL;
    __try {
        result = ((larp_create)create)(self, desc, riid, out);
    } __except (larp_guard_filter(GetExceptionInformation(), fault, strict, compiler)) {
        *out = NULL;
        result = E_FAIL;
    }
    return result;
}

HRESULT STDMETHODCALLTYPE larp_guard_fault_for_test(void *self, const void *desc, const GUID *riid,
                                                    void **out) {
    (void)self;
    (void)desc;
    (void)riid;
    (void)out;
    return (HRESULT)(*(volatile LONG *)(ULONG_PTR)0x10);
}

HRESULT STDMETHODCALLTYPE larp_guard_execute_fault_for_test(void *self, const void *desc, const GUID *riid,
                                                            void **out) {
    larp_create jump = (larp_create)(ULONG_PTR)0x22;
    return jump(self, desc, riid, out);
}
