/* Deterministic Linux-PAM module, used only inside a disposable guest or the
 * sealed native PAM fixture. No host authentication configuration is read. */
#include <stdlib.h>
#include <string.h>
#include <sys/prctl.h>
#include <sys/resource.h>
#ifdef SEEDDESK_PAM_NATIVE
#include <sys/socket.h>
#include <sys/un.h>
#endif
#include <unistd.h>
typedef struct pam_handle pam_handle_t;
struct pam_message { int msg_style; const char *msg; };
struct pam_response { char *resp; int resp_retcode; };
struct pam_conv { int (*conv)(int, const struct pam_message **, struct pam_response **, void *); void *appdata_ptr; };
extern int pam_get_item(const pam_handle_t *, int, const void **);
extern int pam_set_item(pam_handle_t *, int, const void *);
#ifdef SEEDDESK_PAM_NATIVE
extern int pam_set_data(pam_handle_t *, const char *, void *, void (*)(pam_handle_t *, void *, int));
/* A test launcher alone supplies this connected descriptor. The production
 * helper has no fixture setting or policy-path override. Every event is a
 * content-free phase, held until the test explicitly releases it. */
static void barrier(char phase) {
    const char *value = getenv("PAM_FIXTURE_CONTROL_FD");
    if (!value) _exit(91);
    int fd = atoi(value);
    char release = 0;
    if (write(fd, &phase, 1) != 1 || read(fd, &release, 1) != 1 || release != 1) _exit(92);
}
static void ended(pam_handle_t *pamh, void *data, int status) {
    (void)pamh; (void)data; (void)status;
    barrier('D');
}
#else
static void barrier(char phase) { (void)phase; }
#endif

int pam_sm_authenticate(pam_handle_t *pamh, int flags, int argc, const char **argv) {
    const char *mode = argc ? argv[0] : "steps";
#ifdef SEEDDESK_PAM_NATIVE
    barrier('A');
    if (pam_set_data(pamh, "seeddesk-native-completion", NULL, ended)) return 7;
#endif
    if (!(flags & 1)) return 7; /* require DISALLOW_NULL_AUTHTOK */
    struct rlimit core;
    if (prctl(PR_GET_DUMPABLE) != 0 || getrlimit(RLIMIT_CORE, &core) || core.rlim_cur || core.rlim_max) return 7;
    const void *identity = NULL;
    if (pam_get_item(pamh, 1, &identity) || !identity || strcmp(identity, "seeddesk-unlock")) return 7;
    if (pam_get_item(pamh, 2, &identity) || !identity || strcmp(identity, "seedtest")) return 7;
    if (pam_get_item(pamh, 3, &identity) || !identity || strcmp(identity, "/dev/tty9")) return 7;
    if (pam_get_item(pamh, 8, &identity) || !identity || strcmp(identity, "seedtest")) return 7;
#ifdef SEEDDESK_PAM_NATIVE
    if (!strcmp(mode, "detached")) {
        pid_t child = fork();
        if (child < 0) return 7;
        if (!child) {
            /* Deliberately outlive the helper's process group, retaining its
             * authentication FD. The namespace/custodian must retire us. */
            if (setsid() < 0) _exit(93);
            close(atoi(getenv("PAM_FIXTURE_CONTROL_FD")));
            int fd = socket(AF_UNIX, SOCK_STREAM, 0);
            struct sockaddr_un address = { .sun_family = AF_UNIX };
            memcpy(address.sun_path, "/descendant", sizeof("/descendant"));
            if (fd < 0 || connect(fd, (const struct sockaddr *)&address, sizeof(address)) || write(fd, "R", 1) != 1) _exit(94);
            char release;
            if (read(fd, &release, 1) != 1 || release != 'Q') _exit(95);
            _exit(0);
        }
        barrier('T');
    }
#endif
    if (!strcmp(mode, "crash")) _exit(23);
    if (!strcmp(mode, "hang")) { sleep(130); return 0; }
    if (!strcmp(mode, "maxtries")) return 11;
    if (!strcmp(mode, "change-user")) return pam_set_item(pamh, 2, "root");
    const void *item = NULL;
    if (pam_get_item(pamh, 5, &item) || !item) return 19;
    const struct pam_conv *conv = item;
    if (!strcmp(mode, "ignore-null-response-error")) {
        const struct pam_message message = {4, "Fixture invalid response target."};
        const struct pam_message *messages[] = {&message};
        conv->conv(1, messages, NULL, conv->appdata_ptr);
        return 0;
    }
    if (!strcmp(mode, "oversized") || !strcmp(mode, "unsupported")) {
        char big[2050];
        memset(big, 'x', sizeof(big) - 1); big[sizeof(big) - 1] = 0;
        const struct pam_message invalid = {!strcmp(mode, "unsupported") ? 7 : 4, big};
        const struct pam_message *messages[] = {&invalid};
        struct pam_response *responses = NULL;
        int result = conv->conv(1, messages, &responses, conv->appdata_ptr);
        if (responses) { free(responses[0].resp); free(responses); }
        return result;
    }
    const struct pam_message info = {4, "Touch the fixture device (simulated instruction)."};
    const struct pam_message error = {3, "Fixture informational error."};
    const struct pam_message password = {1, "Fixture password:"};
    const struct pam_message *messages[] = {&info, &error, &password};
    struct pam_response *responses = NULL;
    int result = conv->conv(3, messages, &responses, conv->appdata_ptr);
    barrier('B');
    if (!strcmp(mode, "ignore-conversation-error") && result) return 0;
    if (result) return result;
    int accepted = !responses[0].resp && !responses[1].resp && responses[2].resp && !strcmp(responses[2].resp, "fixture-password");
    for (int i = 0; i < 3; i++) {
        if (responses[i].resp) { memset(responses[i].resp, 0, strlen(responses[i].resp)); free(responses[i].resp); }
    }
    free(responses);
    if (!accepted) return 7;
    const struct pam_message visible = {2, "Fixture visible factor:"};
    const struct pam_message *next[] = {&visible};
    responses = NULL;
    result = conv->conv(1, next, &responses, conv->appdata_ptr);
    barrier('V');
    if (result) return result;
    accepted = responses[0].resp && !strcmp(responses[0].resp, "123456");
    if (responses[0].resp) { memset(responses[0].resp, 0, strlen(responses[0].resp)); free(responses[0].resp); }
    free(responses);
    return accepted ? 0 : 7;
}
int pam_sm_acct_mgmt(pam_handle_t *pamh, int flags, int argc, const char **argv) {
    (void)flags;
    barrier('C');
    const char *mode = argc ? argv[0] : "accept";
    int result = 0;
    if (!strcmp(mode, "deny")) result = 6;
    if (!strcmp(mode, "expired")) result = 12;
    if (!strcmp(mode, "change-user")) result = pam_set_item(pamh, 2, "root");
    barrier('K');
    return result;
}
