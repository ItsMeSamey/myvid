// Only loaded into the disposable private nested MyWM process. Never install
// or preload this library in the user's running Wayland session.
#include <sys/prctl.h>
#include <unistd.h>
__attribute__((constructor)) static void restrict_proc_exe(void) {
 if(prctl(PR_SET_DUMPABLE,0,0,0,0)<0)_exit(87);
}
