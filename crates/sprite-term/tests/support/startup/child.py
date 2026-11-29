import os,signal,time
signal.signal(signal.SIGHUP,signal.SIG_IGN)
signal.signal(signal.SIGTERM,signal.SIG_IGN)
path = os.environ['SPRITE_C05_PID']
with open(path + '.tmp', 'w') as file:
    file.write(str(os.getpid()))
os.rename(path + '.tmp', path)
time.sleep(10)
