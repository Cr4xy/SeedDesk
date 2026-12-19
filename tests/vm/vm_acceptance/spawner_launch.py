"""
Runner-owned witness for the installed-launch check: verifies via pidfd (without signaling) account
UID/groups, full capability bounding set, no no-new-privileges flag (needed for sudo), and an
immediate delegated launch group.
The backend then runs `sudo -n /usr/bin/true` in that terminal's shell to prove sudo works inside
the launch.
"""
SOURCE = r'''
import json, os, pathlib, pwd, re, select, sys
account = pwd.getpwnam('seedtest')
terminal=int(sys.argv[3]); birth=int(sys.argv[4])
def read(name):
 return pathlib.Path('/proc/'+str(terminal)+'/'+name).read_text()
def current_birth():
 return int(read('stat').rsplit(')',1)[1].split()[19])
host_status=pathlib.Path('/proc/1/status').read_text()
host_cap=next(line.split()[1] for line in host_status.splitlines() if line.startswith('CapBnd:'))
terminal_fd=os.pidfd_open(terminal)
try:
 if current_birth()!=birth: raise RuntimeError('owned terminal identity changed')
 status=dict(line.split(':',1) for line in read('status').splitlines() if ':' in line)
 cgroup=next(line[3:] for line in read('cgroup').splitlines() if line.startswith('0::'))
 watcher=select.poll(); watcher.register(terminal_fd,select.POLLIN)
 if current_birth()!=birth or watcher.poll(0): raise RuntimeError('owned terminal retired while it was read')
finally:
 os.close(terminal_fd)
actual={'uids':[int(value) for value in status['Uid'].split()[:3]],
        'gids':[int(value) for value in status['Gid'].split()[:3]],
        'groups':sorted(int(value) for value in status['Groups'].split()),
        'cap':status['CapBnd'].strip(),'nnp':int(status['NoNewPrivs']),'cgroup':cgroup}
expected={'uids':[account.pw_uid]*3,'gids':[account.pw_gid]*3,
          'groups':sorted(os.getgrouplist('seedtest',account.pw_gid)),'cap':host_cap,'nnp':0}
if {key:actual[key] for key in expected}!=expected:
 raise RuntimeError('credential/capability witness differs: '+repr(actual))
launch=r'/user\.slice/user-'+str(account.pw_uid)+r'\.slice/session-[A-Za-z0-9]+\.scope/seeddesk/seeddesk-applications/launch-[1-9][0-9]{0,19}'
if re.fullmatch(launch,cgroup) is None:
 raise RuntimeError('the terminal was not born in a launch group of its own: '+repr(cgroup))
publish({'stage':'verified','credentials':actual})
'''
