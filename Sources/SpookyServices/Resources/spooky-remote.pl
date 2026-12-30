#!/usr/bin/perl

use strict;
use warnings;

# 每条 Git 命令都经 run 启动一次包装器，这里只加载 run 用到的模块；其余模块在用到它们的地方 require。
use IO::Select;
use IO::Socket::UNIX;
use POSIX qw(EAGAIN EEXIST EINTR ENOENT ENOTDIR setsid WNOHANG);
use Time::HiRes qw(time sleep);

# 登录时的 umask：run 启动的命令按它运行，替换写入的新文件按它取权限。
my $login_umask = umask;

# 包装器自己的路径；常驻通道里的请求会改写进程标题，回调入口的路径从这里取。
my $wrapper = $0;

# 包装器只管理本会话的操作与临时文件，凭据只在内存和 socket 中传递。
umask 0077;
$SIG{PIPE} = 'IGNORE';
my $mode = $0 =~ /-git-askpass\z/ ? 'askpass'
    : $0 =~ /-askpass\z/ ? 'ssh-askpass'
    : $0 =~ /-gpg\z/ ? 'gpg'
    : $0 =~ /-ssh-keygen\z/ ? 'ssh-keygen' : (shift(@ARGV) // '');

# 随机标识来自内核，不能由仓库内容决定操作身份。
sub identifier {
    open my $random, '<:raw', '/dev/urandom' or die "random source unavailable\n";
    read($random, my $bytes, 24) == 24 or die "random source failed\n";
    close $random;
    return unpack('H*', $bytes);
}

# 单行 JSON 有明确上限，拒绝截断报文和无限增长的输入。
sub read_message {
    my ($handle) = @_;
    require JSON::PP;
    my $data = '';

    while (length($data) <= 8 * 1024 * 1024) {
        my $count = sysread($handle, my $chunk, 4096);

        # run 等待控制报文时，子命令退出的 CHLD 信号会打断读取，重读即可
        next if !defined($count) && $! == EINTR;

        die "relay channel closed\n" unless $count;
        $data .= $chunk;
        my $end = index($data, "\n");

        if ($end >= 0) {
            $data = substr($data, 0, $end);
            last;
        }
    }

    die "relay message too large\n" if length($data) > 8 * 1024 * 1024;
    return JSON::PP::decode_json($data);
}

# 每条应答写全，远端断线不能被误认为请求已交付。
sub write_message {
    my ($handle, $message) = @_;
    require JSON::PP;
    my $data = JSON::PP::encode_json($message) . "\n";

    while (length $data) {
        my $count = syswrite($handle, $data);
        die "relay write failed\n" unless $count;
        substr($data, 0, $count, '');
    }
}

# 只信任由当前用户创建的私有会话目录，拒绝符号链接和宽权限。
sub check_session {
    my ($session) = @_;
    my @attributes = lstat($session);

    die "invalid session directory\n" unless @attributes && -d _ && !-l _
        && $attributes[4] == $< && ($attributes[2] & 0777) == 0700;
}

# 会话令牌只在发回调请求时用到，其它模式只核对会话目录。
sub session_info {
    my ($session) = @_;
    check_session($session);
    require JSON::PP;

    open my $file, '<:raw', "$session/session.json" or die "session unavailable\n";
    local $/;
    my $info = JSON::PP::decode_json(<$file>);
    close $file;
    return $info;
}

# 请求始终走当前主连接转发的 Unix socket，并等待一次性应答。
sub relay_request {
    my ($session, $request, $timeout) = @_;
    my $info = session_info($session);
    local $SIG{ALRM} = sub { die "relay request timed out\n" };
    alarm($timeout);
    my $response;

    my $answered = eval {
        my $socket = IO::Socket::UNIX->new(
            Type => SOCK_STREAM,
            Peer => "$session/relay.sock"
        ) or die "relay unavailable\n";
        $request->{token} = $info->{token};
        $request->{id} = identifier();
        write_message($socket, $request);
        $response = read_message($socket);
        close $socket;
        1;
    };
    my $error = $@;

    # 连不上、读写失败时同样先取消定时器：留下的定时器会在之后的清理中途按默认处理结束整个进程
    alarm(0);
    die $error unless $answered;
    die "relay request refused\n" unless $response->{accepted};
    return $response->{value} // '';
}

# 控制只发到操作自己的 socket，不按来自客户端的任意 PID 发信号。
sub cancel_operation {
    my ($session, $operation, $grace) = @_;
    die "invalid operation identifier\n" unless $operation =~ /\A[a-f0-9-]{36}\z/;
    open my $flag, '>', "$session/cancel-$operation" or return 0;
    close $flag;
    my $deadline = time() + $grace + 5;

    while (time() < $deadline) {
        return 1 if -f "$session/$operation/done";
        my $socket = IO::Socket::UNIX->new(
            Type => SOCK_STREAM,
            Peer => "$session/$operation/control.sock"
        );

        if ($socket) {
            my $confirmed = eval {
                local $SIG{ALRM} = sub { die "cancel confirmation timed out\n" };
                alarm(int($grace) + 4);
                write_message($socket, { cancel => \1 });
                my $reply = read_message($socket);
                $reply->{confirmed} ? 1 : 0;
            };

            # 读写失败时同样先取消定时器：留下的定时器会在之后的重试或清理中途按默认处理结束整个进程
            alarm(0);
            close $socket;
            return 1 if $confirmed;
        }

        sleep(0.05);
    }

    return 0;
}

# 主连接消失后终止本会话的进程组，再删除所有运行时文件。
sub clean_session {
    my ($session) = @_;
    return unless -d $session;
    opendir my $directory, $session or return;
    my @operations = grep { /\A[a-f0-9-]{36}\z/ } readdir($directory);
    closedir $directory;

    my $confirmed = 1;

    for my $operation (@operations) {
        # 已结束的操作，以及目录已被看守过期删掉的操作不用取消：跳过它们，不留取消标记，也不空等确认
        next if -f "$session/$operation/done" || !-d "$session/$operation";

        $confirmed = cancel_operation($session, $operation, 2) && $confirmed;
    }

    if ($confirmed) {
        require File::Path;

        # 删除期间到达的取消会在已经列过的目录里留下取消标记，目录因此删不掉；还在就再删一遍，最多三遍
        for (1 .. 3) {
            File::Path::remove_tree($session);
            last unless -d $session;
        }
    }

    return $confirmed;
}

# 删掉结束超过保留期的操作目录与过期的取消标记，会话开得再久，其中的文件也不会越积越多；
# 保留期内对已结束操作的取消照样直接得到确认，执行中的操作与它的取消标记不动。
sub prune_operations {
    my ($session, $retention) = @_;
    my $expired = time() - $retention;
    opendir my $directory, $session or return;
    my @names = readdir($directory);
    closedir $directory;

    for my $operation (grep { /\A[a-f0-9-]{36}\z/ } @names) {
        my $finished = (stat("$session/$operation/done"))[9];
        next unless defined($finished) && $finished < $expired;

        unlink(
            "$session/cancel-$operation",
            "$session/$operation/control.sock",
            "$session/$operation/done"
        );
        rmdir("$session/$operation");
    }

    # 没有操作目录的取消标记属于没开始执行或目录已删掉的操作
    for my $marker (grep { /\Acancel-[a-f0-9-]{36}\z/ } @names) {
        my $created = (stat("$session/$marker"))[9];

        next if !defined($created)
            || $created >= $expired
            || -d "$session/" . substr($marker, length('cancel-'));

        unlink("$session/$marker");
    }
}

# 部署新版本时按访问时间删掉长期没人用的旧版本：这里把包装器的访问时间更新为现在，修改时间保持安装时的值。
# 挂载选项可能让读取不更新访问时间，所以明确更新；经常驻通道执行的命令不会重新读取包装器文件，会话存续期间由看守定期更新。
sub record_use {
    my $modified = (stat $wrapper)[9];
    utime(time, $modified, $wrapper) if defined $modified;
}

# 看守经中继的心跳确认 A 仍连着，心跳失败时返回；
# 看守在写入令牌之后分出，这时 A 可能还没把中继转发进来：转发的 socket 出现之前不发心跳，
# 等满容忍期仍没有出现按心跳失败处理。
# 第一轮先清理一遍过期的操作并记下包装器的使用，之后每过保留期的五分之一做一遍。
# 没有回应算网络停顿，SSH 连接这时可能还撑得住，连续超过容忍期都没有成功的心跳才返回；
# 连不上转发的 socket、通道被关闭或请求被拒绝说明主连接或中继已经没了，立即返回。
sub watch_session {
    my ($session, $tolerance, $retention) = @_;
    my $started = time();

    until (-S "$session/relay.sock") {
        return if !-d $session || time() - $started > $tolerance;

        sleep(0.5);
    }

    my $answered = time();
    my $pruned = 0;

    while (-d $session) {
        my $alive = eval {
            relay_request($session, { kind => 'heartbeat', operation => '' }, 3);
            1;
        };

        if ($alive) {
            $answered = time();
        } elsif ($@ ne "relay request timed out\n" || time() - $answered > $tolerance) {
            return;
        }

        if (time() - $pruned >= $retention / 5) {
            prune_operations($session, $retention);
            record_use();
            $pruned = time();
        }

        sleep(0.5);
    }
}

# 分出会话的看守进程，看守结束后清理会话；分不出来时删掉刚写的令牌再报错，会话目录留给 A 的关闭流程。
# 看守脱离调用方的进程组，不留调用方的标准输入输出与其它描述符：调用方读到输出结束就能继续，不被看守拖住。
# 等看守脱离进程组、写好进程标题才返回：调用方随即退出也不会连带结束它，按进程标题立即就能找到它。
sub start_watcher {
    my ($session, $tolerance, $retention) = @_;
    my $fail = sub { unlink "$session/session.json"; die "cannot watch session\n" };

    pipe(my $ready_read, my $ready_write) or $fail->();
    my $pid = fork();
    $fail->() unless defined $pid;

    if ($pid) {
        close $ready_write;
        read($ready_read, my $ready, 1);
        close $ready_read;
        return;
    }

    close $ready_read;
    setsid();
    open STDIN, '<', '/dev/null';
    open STDOUT, '>', '/dev/null';
    open STDERR, '>', '/dev/null';
    $SIG{HUP} = 'IGNORE';

    # 进程标题写成 “包装器 watch 会话目录”，按命令行能找到某个会话的看守
    $0 = "$wrapper watch $session";
    syswrite($ready_write, '1');

    # 调用方可能把别的管道留在 3 号及以后的描述符上，连同握手的管道逐个关掉
    my $limit = POSIX::sysconf(POSIX::_SC_OPEN_MAX()) // 256;
    POSIX::close($_) for 3 .. ($limit < 4096 ? $limit : 4096) - 1;

    watch_session($session, $tolerance, $retention);
    clean_session($session);
    exit 0;
}

# 子进程独占一个进程组，控制连接只终止这组中的进程。
sub run_operation {
    my ($session, $operation, $grace, @command) = @_;
    check_session($session);
    die "invalid operation identifier\n" unless $operation =~ /\A[a-f0-9-]{36}\z/;
    die "invalid cancellation grace\n" unless $grace =~ /\A\d+(?:\.\d+)?\z/ && $grace <= 30;
    mkdir("$session/$operation", 0700) or die "operation already exists\n";
    my $socket = IO::Socket::UNIX->new(
        Type => SOCK_STREAM,
        Local => "$session/$operation/control.sock",
        Listen => 4
    ) or die "operation control unavailable\n";

    # 子命令一退出，CHLD 处理就往自唤醒管道写一个字节，等在 select 上的循环随即醒来回收它；
    # 处理要在 fork 之前装上，退出得早的子命令同样不会漏掉。
    pipe(my $wake_read, my $wake_write) or die "process monitor unavailable\n";
    IO::Handle::blocking($wake_write, 0);
    local $SIG{CHLD} = sub { syswrite($wake_write, '1') };

    my $pid = start_process($session, $operation, [$socket, $wake_read, $wake_write], @command);
    $SIG{HUP} = 'IGNORE';

    my ($status, $cancelled, $reply_socket) = supervise_process(
        $pid,
        $grace,
        "$session/cancel-$operation",
        $socket,
        $wake_read
    );

    open my $done, '>', "$session/$operation/done" or die "cannot confirm operation\n";
    close $done;
    eval { write_message($reply_socket, { confirmed => \1 }) } if $reply_socket;
    close $socket;
    unlink "$session/$operation/control.sock";
    my $code = $status >> 8;
    my $signal = $status & 127;

    # 随机操作标识使 Git 的 255 与 SSH 的 255 可被可靠地区分。
    print STDERR "\x1eSPOOKY:$operation:$code:$signal:" . ($cancelled ? 1 : 0) . "\x1f";
    return $signal ? 128 + $signal : $code;
}

# 在新的会话与进程组里启动子命令，等它脱离包装器的进程组后返回 PID；
# 子命令不继承包装器持有的描述符与 CHLD 处理。
sub start_process {
    my ($session, $operation, $inherited, @command) = @_;
    pipe(my $ready_read, my $ready_write) or die "process handshake unavailable\n";
    my $pid = fork();
    die "cannot start operation\n" unless defined $pid;

    if ($pid == 0) {
        $SIG{CHLD} = 'DEFAULT';
        close $ready_read;
        close $_ for @$inherited;
        setsid() >= 0 or POSIX::_exit(126);
        syswrite($ready_write, '1');
        close $ready_write;
        $SIG{PIPE} = 'DEFAULT';
        $SIG{HUP} = 'DEFAULT';

        # 清洗优先级高于 -c 的变量，使所有交互都经过本会话中继。
        delete @ENV{qw(GIT_EDITOR GIT_SEQUENCE_EDITOR GIT_ASKPASS SSH_ASKPASS
            SSH_ASKPASS_REQUIRE GIT_SSH GIT_SSH_COMMAND GIT_SSH_VARIANT
            GIT_DIR GIT_WORK_TREE GIT_COMMON_DIR GIT_INDEX_FILE
            GIT_OBJECT_DIRECTORY GIT_ALTERNATE_OBJECT_DIRECTORIES
            GIT_NAMESPACE GIT_PREFIX GIT_CONFIG_PARAMETERS GIT_CONFIG_COUNT SPOOKY_SIGNING)};
        $ENV{LANG} = $ENV{LC_ALL} = 'en_US.UTF-8';
        $ENV{GIT_TERMINAL_PROMPT} = '0';
        $ENV{SPOOKY_SESSION} = $session;
        $ENV{SPOOKY_OPERATION} = $operation;
        $ENV{GIT_SSH_VARIANT} = 'ssh';

        # 包装器自己的模式直接在这个子进程里执行；serve 只由单独启动的包装器打开，照旧 exec
        my ($program, @arguments) = @command;
        execute_mode(@arguments) if $program eq $wrapper && ($arguments[0] // '') ne 'serve';

        # 命令按登录时的 umask 运行，Git 新建的文件与直接登录执行时权限相同
        umask $login_umask;
        exec { $command[0] } @command or POSIX::_exit(127);
    }

    close $ready_write;
    read($ready_read, my $ready, 1);
    close $ready_read;
    return $pid;
}

# 等子命令连同它的进程组全部退出，期间响应取消标记与控制连接；
# 返回退出状态、是否取消，以及等待确认的控制连接。
sub supervise_process {
    my ($pid, $grace, $flag, $socket, $wake) = @_;
    my $selector = IO::Select->new($socket, $wake);
    my ($status, $cancelled, $deadline, $reply_socket);

    while (1) {
        if (!$cancelled && -f $flag) {
            $cancelled = 1;
            kill 'TERM', -$pid;
            $deadline = time() + $grace;
        }

        if (!defined($status) && waitpid($pid, WNOHANG) == $pid) {
            $status = $?;

            # 子命令退出后仍留在组内的后代同样属于本操作，必须回收。
            if (kill(0, -$pid)) {
                kill 'TERM', -$pid;
                $deadline //= time() + $grace;
            }
        }

        last if defined($status) && !kill(0, -$pid);

        if (defined($deadline) && time() >= $deadline) {
            kill 'KILL', -$pid;
        }

        # 50 ms 的步长兜底：CHLD 恰好落在上面的检查与 select 之间时，最多再等一圈
        for my $handle ($selector->can_read(0.05)) {
            if ($handle == $wake) {
                sysread($wake, my $bytes, 64);
                next;
            }

            my $client = $handle->accept();
            next unless $client;

            # 控制 socket 位于 0700 目录内，控制报文仍设短超时。
            my $request = eval {
                local $SIG{ALRM} = sub { die "control timed out\n" };
                alarm(2);
                my $request = read_message($client);
                alarm(0);
                $request;
            };

            # 读取失败时定时器还在走，不取消就会在 eval 之外按默认处理结束 run
            alarm(0);

            if ($request && $request->{cancel}) {
                $cancelled = 1;
                kill 'TERM', -$pid;
                $deadline //= time() + $grace;
                $reply_socket = $client;
            } else {
                close $client;
            }
        }
    }

    return ($status, $cancelled, $reply_socket);
}

# 解析 git config -z --get-regexp 输出，按出现顺序应用末项覆盖；空值或纯空白清除生效值并回退默认程序。
sub select_configured_program {
    my ($output, $fallback) = @_;
    my $selected;

    for my $record (split /\0/, ($output // '')) {
        next unless length $record;

        my (undef, $value) = split /\n/, $record, 2;
        $value //= '';
        $value =~ s/\A\s+//;
        $value =~ s/\s+\z//;

        $selected = length($value) ? $value : undef;
    }

    return defined($selected) ? $selected : $fallback;
}

# 读取指定仓库生效的程序配置；清理本会话追加的 -c 覆盖，避免读取到包装器自己。
sub configured_program_in {
    my ($repo_path, $pattern, $fallback) = @_;
    return $fallback unless defined($repo_path) && length($repo_path);

    local %ENV = %ENV;
    delete @ENV{qw(GIT_CONFIG_PARAMETERS GIT_CONFIG_COUNT)};
    open(my $config, '-|', 'git', '-C', $repo_path, 'config', '--type=path', '-z', '--get-regexp', $pattern)
        or return $fallback;
    local $/;
    my $output = <$config> // '';
    close $config;

    return select_configured_program($output, $fallback);
}

# 签名程序沿用仓库生效的配置；读取时去掉本会话追加的 -c 覆盖，否则查到的是包装器自己。
sub configured_program {
    my ($pattern, $fallback) = @_;
    local %ENV = %ENV;
    delete @ENV{qw(GIT_CONFIG_PARAMETERS GIT_CONFIG_COUNT)};
    open(my $config, '-|', 'git', 'config', '--type=path', '-z', '--get-regexp', $pattern) or return $fallback;
    local $/;
    my $output = <$config> // '';
    close $config;

    return select_configured_program($output, $fallback);
}

# 找不到签名程序时与 Git 自己启动失败的报错一致，原始错误随签名失败一起保留。
sub exec_program {
    my ($program, @arguments) = @_;
    {
        no warnings 'exec';
        exec { $program } $program, @arguments;
    }
    print STDERR "fatal: cannot exec '$program': $!\n";
    POSIX::_exit(127);
}

# gpg 以 loopback 方式在状态输出里索取口令；只有真正索取时才经中继询问，agent 已缓存或密钥无口令时不打扰用户。
sub sign_with_relay {
    my ($program, @arguments) = @_;
    require Encode;
    require Fcntl;
    my $session = $ENV{SPOOKY_SESSION} // die "callback session missing\n";
    my $operation = $ENV{SPOOKY_OPERATION} // die "callback operation missing\n";
    pipe(my $status_read, my $status_write) or die "signing channel unavailable\n";
    pipe(my $command_read, my $command_write) or die "signing channel unavailable\n";
    my $pid = fork();
    die "cannot start signing program\n" unless defined $pid;

    if ($pid == 0) {
        close $status_read;
        close $command_write;
        open(STDERR, '>&', $status_write) or POSIX::_exit(126);

        # 命令管道要跨过 exec 留给 gpg，Perl 默认给新描述符设了 close-on-exec。
        fcntl($command_read, Fcntl::F_SETFD(), 0) or POSIX::_exit(126);
        exec_program($program, '--pinentry-mode', 'loopback', '--command-fd', fileno($command_read), @arguments);
    }

    close $status_write;
    close $command_read;
    my ($pending, $hint, $open) = ('', '', 1);

    # Git 从标准错误读取状态行，这里原样转发；口令只写进 gpg 的命令管道。
    while (sysread($status_read, my $chunk, 4096)) {
        syswrite(STDERR, $chunk);
        $pending .= $chunk;

        while ((my $end = index($pending, "\n")) >= 0) {
            my $line = substr($pending, 0, $end + 1, '');
            next unless $open;

            if ($line =~ /\A\[GNUPG:\] USERID_HINT (.*)\n\z/) {
                $hint = $1;
            } elsif ($line =~ /\A\[GNUPG:\] GET_HIDDEN passphrase\.enter/) {
                my $request = {
                    kind => 'signing',
                    operation => $operation,
                    prompt => Encode::decode('UTF-8', $hint)
                };
                my $value = eval { relay_request($session, $request, 120) };

                # 用户取消或中继不可用时关闭命令管道，gpg 随即以取消结束。
                if (defined $value) {
                    syswrite($command_write, Encode::encode('UTF-8', $value) . "\n");
                } else {
                    close $command_write;
                    $open = 0;
                }
            } elsif ($line =~ /\A\[GNUPG:\] GET_(?:BOOL|LINE) /) {
                # 签名不应再有其它提问，回答空行可能让 gpg 反复追问，直接结束输入。
                close $command_write;
                $open = 0;
            }
        }
    }

    waitpid($pid, 0);
    return $? & 127 ? 128 + ($? & 127) : $? >> 8;
}

# 常驻通道的帧，两个方向相同：长度（其后的字节数）、类型、请求标识、负载，整数都是大端。
# A 发来的类型：
#   1 执行（EXEC_START），负载是 1 字节的标志（第 0 位：可压缩标准输出；第 1 位：流式标准输入；第 2 位：标准输出滑动窗口流控）、
#     参数个数、逐个参数的长度与内容，其余字节是初始标准输入；
#   2 放弃（ABORT），不再要这个请求的输出并关掉它的管道；
#   3 探测（PROBE），没有负载；
#   4 流式标准输入数据块（STDIN_DATA）；
#   5 流式标准输入结束（STDIN_EOF），没有负载；
#   6 取消（CANCEL），负载是目标请求标识、宽限毫秒数与操作 UUID；
#   7 回调应答（CALLBACK_RESP），负载是 JSON 响应字节；
#   8 标准输出确认（STDOUT_ACK），负载是 4 字节大端无符号确认字节数。
# 发给 A 的类型：
#   0 就绪（READY），标识是协议版本，负载是 1 字节的能力标志（第 0 位：能压缩；第 1 位：支持标准输出滑动窗口流控）；
#   1、2 是标准输出、标准错误的一块；
#   3 退出（EXIT），负载是 1 字节退出码；
#   4 压缩过的一块标准输出（STDOUT_COMPRESSED）；
#   5 探测应答（PROBE_REPLY），标识与探测帧相同，没有负载；
#   6 流式标准输入确认（STDIN_ACK），负载是 4 字节已写入子进程管道的累计字节数；
#   7 回调请求（CALLBACK_REQ），负载是不带换行的原始 JSON 行；
#   8 取消结果（CANCEL_RESULT），负载是 1 字节确认状态（1 已确认，0 未确认）。
# 一个请求的压缩块连起来是一条 raw deflate 流，每块以同步刷新结尾，A 收到一块就能解出一块。
use constant {
    SERVE_VERSION => 3,
    SERVE_REQUEST_LIMIT => 8 * 1024 * 1024 + 5,
    SERVE_CHUNK => 64 * 1024,
    SERVE_STDIN_WINDOW => 1024 * 1024,
    SERVE_STDIN_ACK_THRESHOLD => 256 * 1024,
    SERVE_STDOUT_WINDOW => 2 * 1024 * 1024,
    SERVE_CALLBACK_LIMIT => 8 * 1024 * 1024,
    SERVE_MAX_CALLBACK_CLIENTS => 64,
    SERVE_CALLBACK_READ_TIMEOUT => 30,
};

# 不到这个字节数的标准输出块原样发，不喂给压缩器。
use constant SERVE_COMPRESS_MINIMUM => 512;

# 命令退出之后，每个输出管道最多再转发的字节数。
# 命令退出时管道里它写下的内容不超过管道容量：macOS 上最大 64 KiB，Linux 上非特权进程默认最多调到 1 MiB，转发这么多足以送完；
# 脱离进程组的后代之后不停写进来的内容随管道关闭丢弃，收尾不会一直转发下去。
use constant SERVE_DRAIN_LIMIT => 1024 * 1024;

# 标记常驻通道写往标准输出失败，让外层完成监听与回调清理后再以退出码 1 退出。
my $SERVE_WRITE_FAILED = \"serve write failed";

# 一个会话的命令都经这一条 SSH 会话执行：每个请求在自己的子进程里照单独启动包装器的方式执行，输出与退出码逐帧发回。
# 同时监听会话里的 relay.sock，把本机回调请求和应答经同一条 SSH 通道双向转发。
# 标准输入结束、标准输出写不出去，或会话目录已经不在时退出；执行中的请求不结束，照常执行完。
sub serve {
    my ($session) = @_;
    check_session($session);

    my $relay_path = "$session/relay.sock";
    unlink $relay_path if lstat($relay_path);

    my $relay_server = IO::Socket::UNIX->new(
        Type => SOCK_STREAM,
        Local => $relay_path,
        Listen => 32
    ) or die "relay socket unavailable\n";
    IO::Handle::blocking($relay_server, 0);

    # 子进程一退出，CHLD 处理就往自唤醒管道写一个字节，等在 select 上的循环随即醒来回收它
    pipe(my $wake_read, my $wake_write) or die "process monitor unavailable\n";
    IO::Handle::blocking($_, 0) for $wake_read, $wake_write;
    $SIG{CHLD} = sub { local $!; syswrite($wake_write, '1') };

    my $state = {
        session => $session,
        relay_server => $relay_server,
        wake => [$wake_read, $wake_write],
        requests => {},
        processes => {},
        cancel_processes => {},
        callbacks => {},
        next_callback_id => 1,
        pending => '',

        # 加载不了 zlib 时照常工作，只是不压缩
        compresses => eval { require Compress::Raw::Zlib; 1 } ? 1 : 0
    };

    my $ok = eval {
        my $checked = time();
        write_frame(0, SERVE_VERSION, pack('C', ($state->{compresses} ? 1 : 0) | 2));

        while (1) {
            my $read_sel = IO::Select->new(
                \*STDIN,
                $wake_read,
                $relay_server,
                serve_outputs($state),
                serve_callback_reads($state)
            );
            my $write_sel = IO::Select->new(
                serve_stdin_writes($state),
                serve_callback_writes($state)
            );

            # 有请求或取消子进程在执行时用 50 ms 的步长兜底：CHLD 恰好落在回收与 select 之间时，
            # 信号处理要等 select 返回才执行，结束帧最多晚一个步长
            my $timeout = (%{$state->{requests}} || %{$state->{cancel_processes}}) ? 0.05 : 1;
            my ($ready_read, $ready_write) = IO::Select->select($read_sel, $write_sel, undef, $timeout);
            my %readable = map { fileno($_) => 1 } @{$ready_read // []};
            my %writable = map { fileno($_) => 1 } @{$ready_write // []};

            # 唤醒的字节只用来打断 select，读掉即可
            if ($readable{fileno($wake_read)}) {
                sysread($wake_read, my $bytes, 4096);
            }

            reap_requests($state);
            relay_outputs($state, \%readable);
            finish_requests($state);
            flush_stdins($state, \%writable);
            accept_callbacks($state) if $readable{fileno($relay_server)};
            read_callbacks($state, \%readable);
            write_callbacks($state, \%writable);
            last if $readable{fileno(STDIN)} && !read_requests($state);

            next if time() - $checked < 1;
            $checked = time();
            prune_stale_callbacks($state, $checked);

            # close 删掉会话目录之后，要等仍在处理的请求与取消全部结束后再退出
            last if !-d $session && !%{$state->{requests}} && !%{$state->{cancel_processes}};
        }

        1;
    };
    my $error = $@;

    cleanup_serve($state);

    if (!$ok) {
        exit 1 if ref($error) && $error == $SERVE_WRITE_FAILED;
        die $error;
    }
}

# 退出前关闭监听与全部回调连接并移除 relay.sock，让 watch_session 立即感知通道断开。
sub cleanup_serve {
    my ($state) = @_;

    if (defined $state->{relay_server}) {
        close $state->{relay_server};
        $state->{relay_server} = undef;
    }

    for my $callback (values %{$state->{callbacks}}) {
        close $callback->{socket} if defined $callback->{socket};
    }

    %{$state->{callbacks}} = ();
    my $relay_path = "$state->{session}/relay.sock";
    unlink $relay_path if -S $relay_path;
}

# 回收退出的子进程：取消进程回收后立即发回 CANCEL_RESULT，普通请求则记下退出状态。
sub reap_requests {
    my ($state) = @_;

    while ((my $pid = waitpid(-1, WNOHANG)) > 0) {
        if (defined(my $cancel_id = delete $state->{cancel_processes}{$pid})) {
            write_frame(8, $cancel_id, pack('C', $? == 0 ? 1 : 0));
            next;
        }

        my $id = delete $state->{processes}{$pid};
        $state->{requests}{$id}{status} = $? if defined $id;
    }
}

# 每个可读的输出管道每轮只转发一块，输出多的请求不会挡住别的请求。
sub relay_outputs {
    my ($state, $readable) = @_;

    for my $id (keys %{$state->{requests}}) {
        my $request = $state->{requests}{$id};

        # 已回收的请求交由 finish_requests 按剩余排空额度统一收尾。
        next if defined $request->{status};

        for my $stream ('output', 'error') {
            my $handle = $request->{$stream};
            relay_chunk($state, $id, $stream) if defined($handle) && $readable->{fileno($handle)};
        }
    }
}

# 子进程已回收的请求：排空管道内既有输出后发出退出帧；开启标准输出流控且信用耗尽时保留请求等待 STDOUT_ACK 补足信用。
# 脱离进程组的后代仍可能拿着管道，遇到 EAGAIN 或达到 SERVE_DRAIN_LIMIT 即关闭管道避免卡死。
sub finish_requests {
    my ($state) = @_;

    for my $id (grep { defined $state->{requests}{$_}{status} } keys %{$state->{requests}}) {
        my $request = $state->{requests}{$id};

        while ($request->{error_drain_left} > 0 && defined($request->{error})) {
            my $count = relay_chunk($state, $id, 'error', $request->{error_drain_left});
            last unless $count;
            $request->{error_drain_left} -= $count;
        }

        if (defined $request->{error}) {
            close $request->{error};
            $request->{error} = undef;
        }

        if (!$request->{flow_control_stdout}) {
            while ($request->{output_drain_left} > 0 && defined($request->{output})) {
                my $count = relay_chunk($state, $id, 'output', $request->{output_drain_left});
                last unless $count;
                $request->{output_drain_left} -= $count;
            }

            if (defined $request->{output}) {
                close $request->{output};
                $request->{output} = undef;
            }
        } else {
            while (
                defined($request->{output})
                && $request->{output_drain_left} > 0
                && $request->{stdout_credit} > 0
            ) {
                my $count = relay_chunk($state, $id, 'output', $request->{output_drain_left});

                if ($count) {
                    $request->{output_drain_left} -= $count;
                } else {
                    # 信用大于 0 仍读出 0（真实 EOF 或当前缓冲已空 EAGAIN）时立即关闭，防止孤儿进程握住写端卡死。
                    if (defined $request->{output}) {
                        close $request->{output};
                        $request->{output} = undef;
                    }

                    last;
                }
            }

            if (defined($request->{output}) && $request->{output_drain_left} <= 0) {
                close $request->{output};
                $request->{output} = undef;
            }
        }

        if (!defined($request->{output}) && !defined($request->{error})) {
            delete $state->{requests}{$id};
            my $status = $request->{status};
            close $request->{stdin_write} if defined $request->{stdin_write};
            write_frame(3, $id, pack('C', $status & 127 ? 128 + ($status & 127) : $status >> 8));
        }
    }
}

# 将各活跃请求可写的标准输入缓冲以非阻塞方式排入子进程管道。
sub flush_stdins {
    my ($state, $writable) = @_;

    for my $id (keys %{$state->{requests}}) {
        my $request = $state->{requests}{$id};
        my $handle = $request->{stdin_write};
        next unless defined($handle) && $writable->{fileno($handle)};

        my $count;

        do {
            $count = syswrite($handle, $request->{stdin_buf});
        } while (!defined($count) && $! == EINTR);

        next if !defined($count) && $! == EAGAIN;

        if (!$count) {
            close_request_stdin($request);
            $request->{stdin_buf} = '';
            next;
        }

        substr($request->{stdin_buf}, 0, $count, '');

        if ($request->{stream_stdin}) {
            $request->{stdin_unacked} += $count;

            if ($request->{stdin_unacked} >= SERVE_STDIN_ACK_THRESHOLD) {
                write_frame(6, $id, pack('N', $request->{stdin_unacked}));
                $request->{stdin_unacked} = 0;
            }
        }

        if (length($request->{stdin_buf}) == 0 && $request->{stdin_eof}) {
            close_request_stdin($request);
        }
    }
}

# 关闭请求的标准输入写入管道并标记已关闭。
sub close_request_stdin {
    my ($request) = @_;

    if (defined $request->{stdin_write}) {
        close $request->{stdin_write};
        $request->{stdin_write} = undef;
    }

    $request->{stdin_closed} = 1;
}

# 接受 relay.sock 上等待中的本机回调连接，超出并发上限直接关闭。
sub accept_callbacks {
    my ($state) = @_;

    while (1) {
        my $client = $state->{relay_server}->accept();

        if (!$client) {
            next if $! == EINTR;
            last;
        }

        if (scalar(keys %{$state->{callbacks}}) >= SERVE_MAX_CALLBACK_CLIENTS) {
            close $client;
            next;
        }

        IO::Handle::blocking($client, 0);
        my $cb_id = allocate_callback_id($state);

        $state->{callbacks}{$cb_id} = {
            socket => $client,
            in_buf => '',
            out_buf => '',
            state => 'reading',
            started => time()
        };
    }
}

# 分配递增的 32 位非零回调标识，绕回 1 并跳过仍在使用的标识。
sub allocate_callback_id {
    my ($state) = @_;
    my $cb_id = $state->{next_callback_id};

    while ($cb_id == 0 || exists $state->{callbacks}{$cb_id}) {
        $cb_id = ($cb_id + 1) & 0xffffffff;
        $cb_id = 1 if $cb_id == 0;
    }

    my $next_id = ($cb_id + 1) & 0xffffffff;
    $state->{next_callback_id} = $next_id == 0 ? 1 : $next_id;
    return $cb_id;
}

# 从就绪的回调连接读取请求行，读到换行后剥除换行并经 CALLBACK_REQ 帧发给 A。
sub read_callbacks {
    my ($state, $readable) = @_;

    for my $cb_id (keys %{$state->{callbacks}}) {
        my $callback = $state->{callbacks}{$cb_id};
        next unless $callback && $callback->{state} eq 'reading';

        my $socket = $callback->{socket};
        next unless defined($socket) && $readable->{fileno($socket)};

        my $count;

        do {
            $count = sysread($socket, my $chunk, 4096);
            $callback->{in_buf} .= $chunk if $count;
        } while (!defined($count) && $! == EINTR);

        next if !defined($count) && $! == EAGAIN;

        if (!$count) {
            close $socket;
            delete $state->{callbacks}{$cb_id};
            next;
        }

        my $end = index($callback->{in_buf}, "\n");

        if ($end >= 0) {
            if ($end > SERVE_CALLBACK_LIMIT) {
                close $socket;
                delete $state->{callbacks}{$cb_id};
                next;
            }

            my $line = substr($callback->{in_buf}, 0, $end);
            $callback->{in_buf} = '';
            $callback->{state} = 'waiting';
            write_frame(7, $cb_id, $line);
        } elsif (length($callback->{in_buf}) > SERVE_CALLBACK_LIMIT) {
            close $socket;
            delete $state->{callbacks}{$cb_id};
        }
    }
}

# 将 A 发回的 CALLBACK_RESP 写回对应的回调 socket，写完或出错后立即关闭并移除。
sub write_callbacks {
    my ($state, $writable) = @_;

    for my $cb_id (keys %{$state->{callbacks}}) {
        my $callback = $state->{callbacks}{$cb_id};
        next unless $callback && $callback->{state} eq 'writing' && length($callback->{out_buf}) > 0;

        my $socket = $callback->{socket};
        next unless defined($socket) && $writable->{fileno($socket)};

        my $count;

        do {
            $count = syswrite($socket, $callback->{out_buf});
        } while (!defined($count) && $! == EINTR);

        next if !defined($count) && $! == EAGAIN;

        if ($count) {
            substr($callback->{out_buf}, 0, $count, '');
            next if length($callback->{out_buf}) > 0;
        }

        close $socket;
        delete $state->{callbacks}{$cb_id};
    }
}

# 清理停留在读取阶段超过超时阈值的僵尸回调连接。
sub prune_stale_callbacks {
    my ($state, $now) = @_;

    for my $cb_id (keys %{$state->{callbacks}}) {
        my $callback = $state->{callbacks}{$cb_id};

        if ($callback->{state} eq 'reading' && $now - $callback->{started} > SERVE_CALLBACK_READ_TIMEOUT) {
            close $callback->{socket};
            delete $state->{callbacks}{$cb_id};
        }
    }
}

# 从请求的一个输出管道读一块转发给 A，读到末尾或出错时关掉管道；返回转发的未压缩原始字节数。
sub relay_chunk {
    my ($state, $id, $stream, $max_bytes) = @_;
    return 0 if defined($max_bytes) && $max_bytes <= 0;

    my $request = $state->{requests}{$id};
    my $limit = SERVE_CHUNK;
    $limit = $max_bytes if defined($max_bytes) && $max_bytes < $limit;

    if ($stream eq 'output' && $request->{flow_control_stdout}) {
        return 0 if $request->{stdout_credit} <= 0;
        $limit = $request->{stdout_credit} if $request->{stdout_credit} < $limit;
    }

    my $count;

    do {
        $count = sysread($request->{$stream}, my $chunk, $limit);

        if ($count && $stream eq 'output') {
            # 按未压缩原始字节数立即扣减滑动窗口信用。
            $request->{stdout_credit} -= $count if $request->{flow_control_stdout};
            relay_output($request, $id, $chunk);
        } elsif ($count) {
            # 标准错误不压缩
            write_frame(2, $id, $chunk);
        }
    } while (!defined($count) && $! == EINTR);

    return $count if $count;
    return 0 if !defined($count) && $! == EAGAIN;

    close $request->{$stream};
    $request->{$stream} = undef;
    return 0;
}

# 读一块标准输入，处理其中完整的请求帧；标准输入结束时返回假。
sub read_requests {
    my ($state) = @_;
    my $count = sysread(STDIN, $state->{pending}, SERVE_CHUNK, length($state->{pending}));
    return 1 if !defined($count) && ($! == EINTR || $! == EAGAIN);
    return 0 unless $count;

    while (length($state->{pending}) >= 4) {
        my $length = unpack('N', $state->{pending});
        die "invalid request frame\n" if $length < 5 || $length > SERVE_REQUEST_LIMIT;
        last if length($state->{pending}) < 4 + $length;

        my ($type, $id) = unpack('x4 C N', $state->{pending});
        my $payload = substr($state->{pending}, 9, $length - 5);
        substr($state->{pending}, 0, 4 + $length, '');

        if ($type == 1) {
            start_request($state, $id, request_arguments($payload));
        } elsif ($type == 2) {
            die "invalid request frame\n" if length($payload);
            abort_request($state, $id);
        } elsif ($type == 3) {
            die "invalid request frame\n" if length($payload);

            # 探测不 fork、立即应答，A 据此量出往返时间
            write_frame(5, $id, '');
        } elsif ($type == 4) {
            receive_stdin_data($state, $id, $payload);
        } elsif ($type == 5) {
            die "invalid request frame\n" if length($payload);
            receive_stdin_eof($state, $id);
        } elsif ($type == 6) {
            cancel_request($state, $id, $payload);
        } elsif ($type == 7) {
            receive_callback_response($state, $id, $payload);
        } elsif ($type == 8) {
            die "invalid request frame\n" unless length($payload) == 4;
            receive_stdout_ack($state, $id, unpack('N', $payload));
        } else {
            die "invalid request frame\n";
        }
    }

    return 1;
}

# 解开执行帧的负载：1 字节的标志，参数个数，逐个参数的长度与内容，其余字节是标准输入。
sub request_arguments {
    my ($payload) = @_;
    die "invalid request frame\n" if length($payload) < 5;
    my ($flags, $count) = unpack('C N', $payload);
    my $offset = 5;
    my @arguments;

    for (1 .. $count) {
        die "invalid request frame\n" if $offset + 4 > length($payload);
        my $length = unpack("x$offset N", $payload);
        $offset += 4;
        die "invalid request frame\n" if $offset + $length > length($payload);
        push @arguments, substr($payload, $offset, $length);
        $offset += $length;
    }

    return ($flags, \@arguments, substr($payload, $offset));
}

# 在子进程里执行一个请求；需要输入时建立非阻塞管道并由主循环写缓冲送入，避免额外的写入进程。
# 标志的第 0 位表示 A 要求压缩标准输出，第 1 位表示流式标准输入，第 2 位表示启用标准输出滑动窗口流控。
sub start_request {
    my ($state, $id, $flags, $arguments, $input) = @_;
    die "duplicate request\n" if $state->{requests}{$id};

    my $stream_stdin = ($flags & 2) ? 1 : 0;
    my $flow_control_stdout = ($flags & 4) ? 1 : 0;
    pipe(my $output_read, my $output_write) or die "cannot start request\n";
    pipe(my $error_read, my $error_write) or die "cannot start request\n";
    my ($input_read, $input_write);

    if ($stream_stdin || length($input)) {
        pipe($input_read, $input_write) or die "cannot start request\n";
    }

    my $pid = fork();
    die "cannot start request\n" unless defined $pid;

    if ($pid == 0) {
        run_request(
            $state,
            $arguments,
            [$output_read, $error_read, $input_write],
            [$input_read, $output_write, $error_write]
        );
    }

    close $_ for $output_write, $error_write;
    IO::Handle::blocking($_, 0) for $output_read, $error_read;

    if (defined $input_read) {
        close $input_read;
        IO::Handle::blocking($input_write, 0);
    }

    $state->{requests}{$id} = {
        pid => $pid,
        output => $output_read,
        error => $error_read,
        compresses => $state->{compresses} && ($flags & 1),
        stream_stdin => $stream_stdin,
        flow_control_stdout => $flow_control_stdout,
        stdout_credit => SERVE_STDOUT_WINDOW,
        output_drain_left => SERVE_DRAIN_LIMIT,
        error_drain_left => SERVE_DRAIN_LIMIT,
        stdin_write => $input_write,
        stdin_buf => $input,
        stdin_eof => $stream_stdin ? 0 : 1,
        stdin_closed => defined($input_write) ? 0 : 1,
        stdin_unacked => 0,
    };
    $state->{processes}{$pid} = $id;
}

# 处理客户端发回的 STDOUT_ACK，校验确认字节数后补足该请求的标准输出滑动窗口信用。
sub receive_stdout_ack {
    my ($state, $id, $bytes) = @_;
    die "invalid request frame\n" unless $bytes > 0;

    my $request = $state->{requests}{$id} or return;
    return unless $request->{flow_control_stdout};

    die "stdout window exceeded\n" if $request->{stdout_credit} + $bytes > SERVE_STDOUT_WINDOW;
    $request->{stdout_credit} += $bytes;
}

# 处理流式标准输入数据块，超出滑动窗口上限时以协议错误结束通道。
sub receive_stdin_data {
    my ($state, $id, $payload) = @_;
    die "invalid request frame\n" if length($payload) > SERVE_CHUNK;

    my $request = $state->{requests}{$id};
    return unless $request && $request->{stream_stdin} && !$request->{stdin_eof} && !$request->{stdin_closed};

    die "stdin window exceeded\n" if length($request->{stdin_buf}) + length($payload) > SERVE_STDIN_WINDOW + SERVE_CHUNK;
    $request->{stdin_buf} .= $payload;
}

# 处理流式标准输入结束标志；缓冲已排空时立即关闭管道让子进程收到 EOF。
sub receive_stdin_eof {
    my ($state, $id) = @_;
    my $request = $state->{requests}{$id};
    return unless $request && $request->{stream_stdin};

    $request->{stdin_eof} = 1;
    close_request_stdin($request) if length($request->{stdin_buf}) == 0 && defined($request->{stdin_write});
}

# 放弃目标请求输出并派出轻量取消子进程确认操作终止。
sub cancel_request {
    my ($state, $cancel_id, $payload) = @_;
    die "invalid request frame\n" if length($payload) < 8 || length($payload) > 128;

    my ($target_req_id, $grace_ms) = unpack('N N', $payload);
    my $op_uuid = substr($payload, 8);
    abort_request($state, $target_req_id) if $target_req_id != 0;

    if ($op_uuid !~ /\A[a-f0-9-]{36}\z/ || $grace_ms > 30_000) {
        write_frame(8, $cancel_id, pack('C', 0));
        return;
    }

    my $pid = fork();

    if (!defined $pid) {
        write_frame(8, $cancel_id, pack('C', 0));
        return;
    }

    if ($pid == 0) {
        $SIG{CHLD} = 'DEFAULT';
        close $_ for @{$state->{wake}}, grep({ defined } $state->{relay_server}),
            serve_request_handles($state),
            map({ $_->{socket} } values %{$state->{callbacks}});
        open(STDIN, '<', '/dev/null');
        open(STDOUT, '>', '/dev/null');
        open(STDERR, '>', '/dev/null');
        my $confirmed = eval { cancel_operation($state->{session}, $op_uuid, $grace_ms / 1000) } ? 1 : 0;
        POSIX::_exit($confirmed ? 0 : 1);
    }

    $state->{cancel_processes}{$pid} = $cancel_id;
}

# 将 A 发回的回调应答填入对应连接写缓冲，待主循环排入 socket。
sub receive_callback_response {
    my ($state, $callback_id, $payload) = @_;
    die "invalid request frame\n" if length($payload) > SERVE_CALLBACK_LIMIT;

    my $callback = $state->{callbacks}{$callback_id};
    return unless $callback && $callback->{state} eq 'waiting';

    my $response = $payload;
    $response .= "\n" unless $response =~ /\n\z/;
    $callback->{out_buf} = $response;
    $callback->{state} = 'writing';
}

# A 不再要这个请求的输出：关掉它的输出与输入管道，之后不再为它发帧；子进程照常执行，退出后回收。
sub abort_request {
    my ($state, $id) = @_;
    my $request = delete $state->{requests}{$id} or return;
    delete $state->{processes}{$request->{pid}};
    close $_ for grep { defined } @{$request}{qw(output error stdin_write)};
}

# 转发一块标准输出：请求要求压缩时，不到 SERVE_COMPRESS_MINIMUM 字节的块原样发，其余的块压缩后发。
# 某一块压完不小于原来的 90% 说明内容压不动：这一块已经进了压缩流，照样按压缩帧发出，这个请求之后的块都原样发。
# 压缩器按请求建、记在请求上，请求结束或被放弃时随请求一起释放。
sub relay_output {
    my ($request, $id, $chunk) = @_;

    if (!$request->{compresses} || length($chunk) < SERVE_COMPRESS_MINIMUM) {
        write_frame(1, $id, $chunk);
        return;
    }

    unless ($request->{deflater}) {
        my $status;

        ($request->{deflater}, $status) = Compress::Raw::Zlib::Deflate->new(
            -Level => 1,
            -WindowBits => -15,
            -AppendOutput => 1
        );

        die "cannot compress output\n" unless $status == Compress::Raw::Zlib::Z_OK();
    }

    # 每块以同步刷新结尾，A 收到这一块就能全部解出
    my $deflater = $request->{deflater};
    my $compressed = '';
    my $status = $deflater->deflate($chunk, $compressed);

    $status = $deflater->flush($compressed, Compress::Raw::Zlib::Z_SYNC_FLUSH())
        if $status == Compress::Raw::Zlib::Z_OK();

    die "cannot compress output\n" unless $status == Compress::Raw::Zlib::Z_OK();

    write_frame(4, $id, $compressed);
    return if length($compressed) < length($chunk) * 0.9;

    $request->{compresses} = 0;
    delete $request->{deflater};
}

# 请求的子进程：只留这个请求自己的管道作标准输入、输出与错误，再按单独启动包装器的方式执行模式。
sub run_request {
    my ($state, $arguments, $unused, $streams) = @_;
    my ($input, $output, $error) = @$streams;
    $SIG{CHLD} = 'DEFAULT';
    close $_ for @{$state->{wake}}, grep({ defined } $state->{relay_server}),
        serve_request_handles($state),
        map({ $_->{socket} } values %{$state->{callbacks}}),
        grep({ defined } @$unused);

    if (defined $input) {
        open(STDIN, '<&', $input) or POSIX::_exit(126);
        close $input;
    } else {
        open(STDIN, '<', '/dev/null') or POSIX::_exit(126);
    }

    open(STDOUT, '>&', $output) or POSIX::_exit(126);
    open(STDERR, '>&', $error) or POSIX::_exit(126);
    close $_ for $output, $error;
    execute_mode(@$arguments);
}

# 在分出的子进程里照单独启动包装器时的状态执行一个模式，执行完退出，不再启动一次 Perl；
# 常驻通道的请求与 run 要执行的包装器自己的模式都经它执行。
sub execute_mode {
    my (@arguments) = @_;

    # 单独启动时包装器一开始就设好的状态：会话文件按 0077 建立，写不出去的管道按错误返回
    umask 0077;
    $SIG{PIPE} = 'IGNORE';

    # 进程标题照单独启动时的命令行写，按命令行查找 run 等进程的办法照样适用
    $0 = join(' ', $wrapper, @arguments);
    @ARGV = @arguments;
    my $mode = shift(@ARGV) // '';

    # die 按 $! 与 $? 取退出码，先清掉分出子进程之前留下的值
    $! = 0;
    $? = 0;
    dispatch($mode);
    exit 0;
}

# 执行中请求的输出管道；开启标准输出流控且信用耗尽时暂不监听标准输出，标准错误始终保持监听。
sub serve_outputs {
    my ($state) = @_;
    my @handles;

    for my $request (values %{$state->{requests}}) {
        push @handles, $request->{output}
            if defined($request->{output}) && (!$request->{flow_control_stdout} || $request->{stdout_credit} > 0);
        push @handles, $request->{error} if defined($request->{error});
    }

    return @handles;
}

# 处于读取状态、需要监听可读事件的回调连接。
sub serve_callback_reads {
    my ($state) = @_;
    return map { $_->{socket} } grep { $_->{state} eq 'reading' && defined($_->{socket}) } values %{$state->{callbacks}};
}

# 仍有待写数据且写端仍打开的请求标准输入管道。
sub serve_stdin_writes {
    my ($state) = @_;
    return map { $_->{stdin_write} }
        grep { defined($_->{stdin_write}) && length($_->{stdin_buf}) > 0 } values %{$state->{requests}};
}

# 处于写回状态且仍有输出缓冲的回调连接。
sub serve_callback_writes {
    my ($state) = @_;
    return map { $_->{socket} }
        grep { $_->{state} eq 'writing' && defined($_->{socket}) && length($_->{out_buf}) > 0 }
        values %{$state->{callbacks}};
}

# 所有活跃请求持有的管道句柄，用于子进程 fork 后统一关闭。
sub serve_request_handles {
    my ($state) = @_;
    return grep { defined } map { @{$_}{qw(output error stdin_write)} } values %{$state->{requests}};
}

# 写出一整帧；标准输出写不出去说明 A 已经断开，抛出标记以便通道清理后退出。
sub write_frame {
    my ($type, $id, $payload) = @_;
    my $data = pack('NCN', 5 + length($payload), $type, $id) . $payload;

    while (length $data) {
        my $count = syswrite(STDOUT, $data);
        next if !defined($count) && $! == EINTR;
        die $SERVE_WRITE_FAILED unless $count;
        substr($data, 0, $count, '');
    }
}

# 文件操作失败：按 “路径: 原因” 写进标准错误并以 1 退出。
# 不用 die：die 的退出码随 errno 变化，会与移动时 “目标已存在” 的专用退出码相撞。
sub fail_path {
    my ($path, $reason) = @_;
    print STDERR "$path: ", ($reason // "$!"), "\n";
    exit 1;
}

# 把数据写全到标准输出；写不出去说明 A 已经放弃这个请求，立即退出。
sub write_output {
    my ($data) = @_;

    while (length $data) {
        my $count = syswrite(STDOUT, $data);
        next if !defined($count) && $! == EINTR;
        exit 1 unless $count;
        substr($data, 0, $count, '');
    }
}

# 按顺序为每个路径写出一条记录，第一个字节是类别：0 不存在，1 带内容，2 超出内联预算、不带内容；
# 1 与 2 接着是修改时间（整秒）与大小，见 record_header，1 的内容紧跟在后面。
# 前面已内联的字节数加上这个文件的大小不超过预算时才内联；不存在指 ENOENT 与 ENOTDIR，其余失败按 fail_path 结束。
sub read_files {
    my ($budget, @paths) = @_;
    die "invalid read budget\n" unless ($budget // '') =~ /\A\d+\z/;
    my $remaining = $budget;

    for my $path (@paths) {
        # 先看类型再打开：打开 FIFO 等特殊文件会一直等下去
        unless (stat $path) {
            fail_path($path) unless $! == ENOENT || $! == ENOTDIR;
            write_output("\0");
            next;
        }

        fail_path($path, 'Is a directory') if -d _;
        fail_path($path, 'Not a regular file') unless -f _;
        open(my $file, '<:raw', $path) or fail_path($path);

        # 修改时间在读之前取：读的过程中文件又被改动时，记下的时间早于内容，A 下次比对仍会发现变化
        my ($size, $modified) = (stat $file)[7, 9];
        my $content = '';
        my $inline = $size <= $remaining;

        # 读进内存再写出，记录里的大小就是随后写出的字节数；读的过程中变大、超出剩余的预算时改按超出预算记录
        while ($inline) {
            my $count = sysread($file, $content, 65536, length $content);
            next if !defined($count) && $! == EINTR;
            fail_path($path) unless defined $count;
            last unless $count;
            $inline = length($content) <= $remaining;
        }

        unless ($inline) {
            $size = (stat $file)[7];
            close $file;
            write_output(record_header(2, $modified, $size));
            next;
        }

        close $file;
        $remaining -= length $content;
        write_output(record_header(1, $modified, length $content));
        write_output($content);
    }
}

# 读取记录的头：类别 1 字节，修改时间与大小各写成高 32 位、低 32 位两个大端整数；
# 不按 64 位整数打包，Perl 不带 64 位整数时同样写得出。修改时间早于 1970 年时按 0 记。
sub record_header {
    my ($kind, $modified, $size) = @_;
    my $header = pack('C', $kind);

    # 拆分用浮点除法：时间与大小都远小于 2^53，结果是精确的整数
    for my $value ($modified < 0 ? 0 : $modified, $size) {
        my $high = int($value / 4294967296);
        $header .= pack('N N', $high, $value - $high * 4294967296);
    }

    return $header;
}

# 流式读取单个普通文件的原始字节并写往标准输出；路径缺失以 2 退出，供调用方区分缺失与权限错误。
sub read_file_stream {
    die "invalid read-file\n" unless @_ == 1 && defined($_[0]) && length($_[0]);
    my ($path) = @_;

    unless (stat $path) {
        exit 2 if $! == ENOENT || $! == ENOTDIR;
        fail_path($path);
    }

    fail_path($path, 'Is a directory') if -d _;
    fail_path($path, 'Not a regular file') unless -f _;
    open(my $file, '<:raw', $path) or fail_path($path);

    while (1) {
        my $count = sysread($file, my $chunk, 65536);
        next if !defined($count) && $! == EINTR;
        fail_path($path) unless defined $count;
        last unless $count;

        write_output($chunk);
    }

    close $file;
}

# 按顺序删除文件，遇到第一个失败就停下；不删目录。
sub delete_files {
    for my $path (@_) {
        unlink($path) or fail_path($path);
    }
}

# 把文件或目录移到新位置；目标已存在时以 3 退出、不覆盖，悬空的符号链接同样算已存在。
sub move_file {
    my ($source, $destination) = @_;
    die "invalid move\n" unless @_ == 2;
    exit 3 if lstat $destination;
    rename($source, $destination) or fail_path($source);
}

# 从根目录起逐级建出目录，已存在的目录不算失败；新目录按登录时的 umask 取权限。
sub make_directory {
    my ($path) = @_;
    die "invalid directory\n" unless @_ == 1 && $path =~ m{\A/};
    umask $login_umask;
    my $level = '';

    for my $component (grep { length } split m{/}, $path) {
        $level .= "/$component";
        next if mkdir $level;
        fail_path($level) unless $! == EEXIST && -d $level;
    }
}

# 按模式执行一次包装器；单独启动与常驻通道里的请求都从这里进入，模式的参数在 @ARGV 里。
sub dispatch {
    my ($mode) = @_;

    if ($mode eq 'create-session') {
        # 这一步在建立连接的关键路径上，不加载 File::Temp：目录名取内核的随机数，名字已被占用时换一个；
        # 名字取 16 个字符，操作目录里控制 socket 的路径才不会超出 Unix socket 的长度上限
        my $session;

        for (1 .. 16) {
            my $candidate = '/tmp/spooky-' . substr(identifier(), 0, 16);

            if (mkdir($candidate, 0700)) {
                $session = $candidate;
                last;
            }

            die "cannot create session: $!\n" unless $! == EEXIST;
        }

        die "cannot create session\n" unless defined $session;

        record_use();
        print "$session\n";
    } elsif ($mode eq 'start-session') {
        # 令牌只经标准输入交来，是一行 64 个小写十六进制字符；内容格式固定，直接拼成 JSON，不加载 JSON::PP。
        # 先写进同一目录的临时文件再改名，读到的 session.json 要么没有、要么完整；写好令牌才分出看守
        my ($session, $tolerance, $retention) = @ARGV;
        die "invalid heartbeat tolerance\n" unless ($tolerance // '') =~ /\A\d+(?:\.\d+)?\z/;
        die "invalid operation retention\n" unless ($retention // '') =~ /\A\d+(?:\.\d+)?\z/;
        check_session($session);

        my $line = <STDIN> // '';
        my ($token) = ($line =~ /\A([a-f0-9]{64})\n\z/) or die "invalid session token\n";
        die "session token already written\n" if -e "$session/session.json";

        my $temporary = "$session/session.json." . identifier();
        my $fail = sub { unlink $temporary; die "$_[0]\n" };

        open(my $file, '>:raw', $temporary) or die "cannot write session token: $!\n";
        print {$file} qq({"token":"$token"}) or $fail->("cannot write session token: $!");
        close($file) or $fail->("cannot write session token: $!");
        rename($temporary, "$session/session.json") or $fail->("cannot write session token: $!");
        start_watcher($session, $tolerance, $retention);
    } elsif ($mode eq 'close') {
        my $session = shift @ARGV;

        # 会话目录已经不在时算关闭成功：删除会话目录之前已确认其中的操作全部结束
        exit 0 if !lstat($session) && $! == ENOENT;

        check_session($session);
        exit(clean_session($session) ? 0 : 1);
    } elsif ($mode eq 'cancel') {
        my ($session, $operation, $grace) = @ARGV;
        check_session($session);
        exit(cancel_operation($session, $operation, $grace) ? 0 : 1);
    } elsif ($mode eq 'run') {
        exit run_operation(@ARGV);
    } elsif ($mode eq 'askpass' || $mode eq 'ssh-askpass' || $mode eq 'editor') {
        require Encode;
        my $session = $ENV{SPOOKY_SESSION} // die "callback session missing\n";
        my $operation = $ENV{SPOOKY_OPERATION} // die "callback operation missing\n";
        my $argument = shift(@ARGV) // '';
        my $request = {
            kind => $mode eq 'ssh-askpass' && $ENV{SPOOKY_SIGNING} ? 'signing' : $mode,
            operation => $operation,
            prompt => Encode::decode('UTF-8', $argument)
        };

        if ($mode eq 'editor') {
            open my $file, '<:raw', $argument or die "editor input unavailable\n";
            read($file, my $content, 4 * 1024 * 1024 + 1);
            close $file;
            die "editor input too large\n" if length($content) > 4 * 1024 * 1024;
            $request->{content} = Encode::decode('UTF-8', $content);
        }

        my $value = relay_request($session, $request, 120);

        if ($mode eq 'editor') {
            open my $file, '>:raw', $argument or die "editor output unavailable\n";
            print {$file} Encode::encode('UTF-8', $value);
            close $file;
        } else {
            print Encode::encode('UTF-8', $value), "\n";
        }
    } elsif ($mode eq 'credential') {
        # Git 的凭据助手协议：get 与 erase 只把地址交给 A，令牌只经中继回到标准输出；store 等动作不交给 A，凭据不另存。
        my $action = shift(@ARGV) // '';
        exit 0 unless $action eq 'get' || $action eq 'erase';

        require Encode;
        my $session = $ENV{SPOOKY_SESSION} // die "callback session missing\n";
        my $operation = $ENV{SPOOKY_OPERATION} // die "callback operation missing\n";
        my %fields;

        # 只取协议、主机与路径；erase 带来的密码与新版 Git 的 capability、wwwauth 等行都丢掉。
        while (my $line = <STDIN>) {
            $line =~ s/\r?\n\z//;
            last if $line eq '';

            my ($key, $value) = split(/=/, $line, 2);
            $fields{$key} = $value if defined $value && $key =~ /\A(?:protocol|host|path)\z/;
        }

        exit 0 unless defined $fields{protocol} && defined $fields{host};

        my $address = "$fields{protocol}://$fields{host}/" . ($fields{path} // '');
        my $request = {
            kind => 'credential',
            operation => $operation,
            prompt => $action,
            content => Encode::decode('UTF-8', $address)
        };

        # A 不回答、拒绝或超时时什么都不输出，Git 接着问 askpass。
        my $value = eval { relay_request($session, $request, 120) } // '';
        print Encode::encode('UTF-8', $value) if $action eq 'get';
    } elsif ($mode eq 'ssh') {
        $ENV{SSH_ASKPASS} = "$wrapper-askpass";
        $ENV{SSH_ASKPASS_REQUIRE} = 'force';
        $ENV{DISPLAY} = 'spooky:0';
        exec '/usr/bin/ssh', '-o', 'ForwardAgent=no', '-o', 'StrictHostKeyChecking=yes', @ARGV;
        die "cannot launch remote ssh\n";
    } elsif ($mode eq 'gpg') {
        my $program = configured_program('^gpg\.(openpgp\.)?program$', 'gpg');

        # 校验签名时不访问网络：关闭按需从密钥服务器取钥与自动检查信任库。
        exec_program($program, '--no-auto-key-retrieve', '--no-auto-check-trustdb', @ARGV)
            if grep { $_ eq '--verify' } @ARGV;

        # Git 签名固定使用 -bsau；其它调用不会索取口令，原样交给 gpg。
        exec_program($program, @ARGV) unless grep { $_ eq '-bsau' } @ARGV;
        exit sign_with_relay($program, @ARGV);
    } elsif ($mode eq 'ssh-keygen') {
        # ssh-keygen 解锁私钥时经 SSH_ASKPASS 回到中继，不会等待不存在的终端；agent 里的密钥不需要口令。
        my $program = configured_program('^gpg\.ssh\.program$', 'ssh-keygen');
        (my $base = $wrapper) =~ s/-ssh-keygen\z//;
        $ENV{SSH_ASKPASS} = "$base-askpass";
        $ENV{SSH_ASKPASS_REQUIRE} = 'force';
        $ENV{DISPLAY} = 'spooky:0';
        $ENV{SPOOKY_SIGNING} = '1';
        exec_program($program, @ARGV);
    } elsif ($mode eq 'read') {
        read_files(@ARGV);
    } elsif ($mode eq 'read-file') {
        read_file_stream(@ARGV);
    } elsif ($mode eq 'delete') {
        delete_files(@ARGV);
    } elsif ($mode eq 'move') {
        move_file(@ARGV);
    } elsif ($mode eq 'mkdir') {
        make_directory(@ARGV);
    } elsif ($mode eq 'inspect') {
        # 支持按模式检查存在性（exists）、目录项（entry，含悬空符号链接）与可执行钩子（hook）。
        my $check = 'exists';
        if (@ARGV && $ARGV[0] =~ /\A--mode=(exists|entry|hook)\z/) {
            $check = $1;
            shift @ARGV;
        }

        for my $path (@ARGV) {
            my $matched = $check eq 'entry' ? (-e $path || -l $path)
                : $check eq 'hook' ? (-f $path && -x $path)
                : (-e $path);
            print(($matched ? '1' : '0'), "\n");
        }
    } elsif ($mode eq 'replace') {
        # 标准输入的内容先写进目标所在目录里独占的临时文件，读满声明的字节数后再改名替换；
        # 出错、输入提前结束或被结束时删掉临时文件，原文件不变。
        my ($target, $size) = @ARGV;
        die "invalid replacement\n" unless defined($size) && length($target) && $size =~ /\A\d+\z/;
        require File::Basename;
        require Fcntl;

        # 目标是符号链接时替换它最终指向的文件，相对链接按链接所在的目录解析
        for (1 .. 40) {
            last unless -l $target;

            my $link = readlink($target) // die "cannot read symbolic link: $!\n";
            $target = $link =~ m{\A/} ? $link : File::Basename::dirname($target) . "/$link";
        }

        die "too many levels of symbolic links\n" if -l $target;

        # 已有的文件要可写，新内容沿用它的权限位；新文件按登录时的 umask
        my $permissions = 0666 & ~$login_umask;

        if (-e $target) {
            die "not a regular file\n" unless -f _;
            die "permission denied\n" unless -w _;
            $permissions = (stat _)[2] & 07777;
        }

        my $temporary = File::Basename::dirname($target) . '/.spooky-' . identifier();
        my $fail = sub { unlink $temporary; die "$_[0]\n" };

        # 取消时包装器先发 TERM，被结束前同样删掉临时文件
        $SIG{$_} = sub { unlink $temporary; POSIX::_exit(1) } for qw(HUP INT TERM);

        sysopen(
            my $file,
            $temporary,
            Fcntl::O_WRONLY() | Fcntl::O_CREAT() | Fcntl::O_EXCL(),
            0600
        ) or die "cannot create temporary file: $!\n";
        binmode $file;
        binmode STDIN;
        chmod($permissions, $temporary) or $fail->("cannot set permissions: $!");

        my $remaining = $size;

        while ($remaining > 0) {
            my $read = sysread(STDIN, my $buffer, $remaining < 65536 ? $remaining : 65536);
            $fail->("cannot read content: $!") unless defined $read;
            $fail->("incomplete content") unless $read;

            print {$file} $buffer or $fail->("cannot write content: $!");
            $remaining -= $read;
        }

        close($file) or $fail->("cannot write content: $!");
        rename($temporary, $target) or $fail->("cannot replace file: $!");
    } elsif ($mode eq 'rewrite-sequence') {
        rewrite_sequence(@ARGV);
    } elsif ($mode eq 'rewrite-message') {
        rewrite_message(@ARGV);
    } elsif ($mode eq 'check-gpg') {
        check_gpg(@ARGV);
    } elsif ($mode eq 'import-gpg-key') {
        import_gpg_key(@ARGV);
    } elsif ($mode eq 'trust-gpg-key') {
        trust_gpg_key(@ARGV);
    } else {
        die "unknown wrapper operation\n";
    }
}

# 尽最大努力在内存中以零字节覆写敏感字符串并清空长度。
sub wipe_secret {
    my ($ref) = @_;
    return unless defined($ref) && defined($$ref);

    my $len = length($$ref);
    substr($$ref, 0, $len, "\0" x $len) if $len > 0;
    $$ref = '';
}

# 将完整字节缓冲写往指定输出句柄，忽略 EINTR 中断。
sub write_all_handle {
    my ($handle, $data) = @_;
    my $offset = 0;

    while ($offset < length($data)) {
        my $count = syswrite($handle, $data, length($data) - $offset, $offset);
        next if !defined($count) && $! == EINTR;
        return 0 unless defined($count) && $count > 0;
        $offset += $count;
    }

    return 1;
}

# 以纯内存非阻塞双管道执行远端 GPG 命令：按需有界捕获 STDOUT，并发排空 STDERR 并写完立即清空内存缓冲。
sub run_gpg_with_pipes {
    my ($program, $before_pass_args, $after_pass_args, $stdin_ref, $pass_ref, $stdout_ref, $stdout_limit) = @_;
    require Fcntl;

    my $has_pass = defined($pass_ref) && length($$pass_ref) > 0;
    my $capture_stdout = defined($stdout_ref);
    $$stdout_ref = '' if $capture_stdout;
    $stdout_limit //= 2 * 1024 * 1024;
    my $stdout_truncated = 0;

    pipe(my $stdin_r, my $stdin_w) or do {
        wipe_secret($stdin_ref);
        wipe_secret($pass_ref) if defined $pass_ref;
        print STDERR "gpg stdin pipe unavailable\n";
        return wantarray ? (1, 0) : 1;
    };

    pipe(my $out_r, my $out_w) or do {
        close $_ for $stdin_r, $stdin_w;
        wipe_secret($stdin_ref);
        wipe_secret($pass_ref) if defined $pass_ref;
        print STDERR "gpg stdout pipe unavailable\n";
        return wantarray ? (1, 0) : 1;
    };

    pipe(my $err_r, my $err_w) or do {
        close $_ for $stdin_r, $stdin_w, $out_r, $out_w;
        wipe_secret($stdin_ref);
        wipe_secret($pass_ref) if defined $pass_ref;
        print STDERR "gpg stderr pipe unavailable\n";
        return wantarray ? (1, 0) : 1;
    };

    my ($pass_r, $pass_w);

    if ($has_pass) {
        pipe($pass_r, $pass_w) or do {
            close $_ for $stdin_r, $stdin_w, $out_r, $out_w, $err_r, $err_w;
            wipe_secret($stdin_ref);
            wipe_secret($pass_ref);
            print STDERR "gpg passphrase pipe unavailable\n";
            return wantarray ? (1, 0) : 1;
        };
    }

    my $pid = fork();

    if (!defined $pid) {
        close $_ for grep { defined } ($stdin_r, $stdin_w, $out_r, $out_w, $err_r, $err_w, $pass_r, $pass_w);
        wipe_secret($stdin_ref);
        wipe_secret($pass_ref) if defined $pass_ref;
        print STDERR "cannot start gpg program\n";
        return wantarray ? (1, 0) : 1;
    }

    if ($pid == 0) {
        $SIG{CHLD} = 'DEFAULT';
        $SIG{PIPE} = 'DEFAULT';
        close $_ for grep { defined } ($stdin_w, $out_r, $err_r, $pass_w);

        open(STDIN, '<&', $stdin_r) or POSIX::_exit(126);
        open(STDOUT, '>&', $out_w) or POSIX::_exit(126);
        open(STDERR, '>&', $err_w) or POSIX::_exit(126);
        close $_ for $stdin_r, $out_w, $err_w;

        my @arguments = @$before_pass_args;

        if (defined $pass_r) {
            # 口令管道读端必须跨 exec 继承给 gpg，清除 Perl 默认设置的 FD_CLOEXEC。
            fcntl($pass_r, Fcntl::F_SETFD(), 0) or POSIX::_exit(126);
            push @arguments, '--passphrase-fd', fileno($pass_r);
        }

        push @arguments, @$after_pass_args;
        exec_program($program, @arguments);
    }

    close $_ for grep { defined } ($stdin_r, $out_w, $err_w, $pass_r);
    binmode STDERR;

    for my $handle (grep { defined } ($stdin_w, $out_r, $err_r, $pass_w)) {
        binmode $handle;
        IO::Handle::blocking($handle, 0);
    }

    my $stdin_off = 0;
    my $pass_off = 0;

    if (length($$stdin_ref) == 0 && defined($stdin_w)) {
        close $stdin_w;
        $stdin_w = undef;
    }

    while (defined($out_r) || defined($err_r) || defined($stdin_w) || defined($pass_w)) {
        my @reads = grep { defined } ($out_r, $err_r);
        my @writes = grep { defined } ($stdin_w, $pass_w);
        my $read_sel = @reads ? IO::Select->new(@reads) : undef;
        my $write_sel = @writes ? IO::Select->new(@writes) : undef;

        my ($ready_read, $ready_write) = IO::Select->select($read_sel, $write_sel, undef, undef);

        if (!$ready_read && !$ready_write) {
            next if $! == EINTR;
            last;
        }

        for my $handle (@{$ready_read // []}) {
            my $count = sysread($handle, my $chunk, 65536);

            if (!defined $count) {
                next if $! == EINTR || $! == EAGAIN;
                $count = 0;
            }

            if ($count == 0) {
                close $handle;

                if (defined($out_r) && $handle == $out_r) {
                    $out_r = undef;
                } elsif (defined($err_r) && $handle == $err_r) {
                    $err_r = undef;
                }
            } elsif (defined($out_r) && $handle == $out_r) {
                if ($capture_stdout && !$stdout_truncated) {
                    my $remaining = $stdout_limit - length($$stdout_ref);

                    if ($remaining >= length($chunk)) {
                        $$stdout_ref .= $chunk;
                    } else {
                        $$stdout_ref .= substr($chunk, 0, $remaining) if $remaining > 0;
                        $stdout_truncated = 1;
                    }
                }
            } else {
                write_all_handle(\*STDERR, $chunk);
            }
        }

        for my $handle (@{$ready_write // []}) {
            if (defined($pass_w) && $handle == $pass_w) {
                my $remaining = length($$pass_ref) - $pass_off;
                my $count = $remaining > 0 ? syswrite($pass_w, $$pass_ref, $remaining, $pass_off) : 0;

                if (!defined $count) {
                    next if $! == EINTR || $! == EAGAIN;
                    close $pass_w;
                    $pass_w = undef;
                    wipe_secret($pass_ref);
                } else {
                    $pass_off += $count;

                    if ($pass_off >= length($$pass_ref)) {
                        close $pass_w;
                        $pass_w = undef;
                        wipe_secret($pass_ref);
                    }
                }
            } elsif (defined($stdin_w) && $handle == $stdin_w) {
                my $remaining = length($$stdin_ref) - $stdin_off;
                my $count = $remaining > 0 ? syswrite($stdin_w, $$stdin_ref, $remaining, $stdin_off) : 0;

                if (!defined $count) {
                    next if $! == EINTR || $! == EAGAIN;
                    close $stdin_w;
                    $stdin_w = undef;
                    wipe_secret($stdin_ref);
                } else {
                    $stdin_off += $count;

                    if ($stdin_off >= length($$stdin_ref)) {
                        close $stdin_w;
                        $stdin_w = undef;
                        wipe_secret($stdin_ref);
                    }
                }
            }
        }
    }

    close $_ for grep { defined } ($out_r, $err_r, $stdin_w, $pass_w);
    wipe_secret($stdin_ref);
    wipe_secret($pass_ref) if defined $pass_ref;

    my $waited;

    do {
        $waited = waitpid($pid, 0);
    } while ($waited < 0 && $! == EINTR);

    my $status = $waited == $pid ? $? : 256;
    my $exit_code = ($status & 127) ? 128 + ($status & 127) : ($status >> 8);
    return wantarray ? ($exit_code, $stdout_truncated) : $exit_code;
}

# 校验远端钥匙环中确实存在目标完整指纹的可用签名私钥（支持主密钥或有效签名子密钥）。
sub remote_has_secret_signing_key {
    my ($program, $fingerprint) = @_;
    my $target = uc($fingerprint);
    my $empty_stdin = '';
    my $stdout = '';

    my ($code, $truncated) = run_gpg_with_pipes(
        $program,
        [
            '--batch',
            '--no-tty',
            '--no-auto-check-trustdb',
            '--with-colons',
            '--with-fingerprint',
            '--list-secret-keys',
            $target,
        ],
        [],
        \$empty_stdin,
        undef,
        \$stdout,
        2 * 1024 * 1024,
    );

    return 0 if $code != 0 || $truncated;

    my ($in_sec, $in_subkey, $primary_usable, $primary_can_sign, $subkey_can_sign, $primary_fpr) = (0, 0, 0, 0, 0, '');

    my $matches_current = sub {
        return $in_sec
            && $primary_usable
            && uc($primary_fpr) eq $target
            && ($primary_can_sign || $subkey_can_sign);
    };

    for my $line (split /\r?\n/, $stdout) {
        next unless length $line;
        my @fields = split /:/, $line, -1;
        my $type = $fields[0] // '';

        if ($type eq 'sec') {
            return 1 if $matches_current->();

            my $validity = $fields[1] // '';
            my $caps = $fields[11] // '';
            my $stub = $fields[14] // '';

            $in_sec = 1;
            $in_subkey = 0;
            $primary_usable = ($validity !~ /\A[redi]\z/ && index($caps, 'D') < 0) ? 1 : 0;
            $primary_can_sign = (($stub eq '' || $stub eq '+') && index($caps, 's') >= 0) ? 1 : 0;
            $subkey_can_sign = 0;
            $primary_fpr = '';
        } elsif ($type eq 'ssb') {
            next unless $in_sec;
            $in_subkey = 1;

            my $validity = $fields[1] // '';
            my $caps = $fields[11] // '';
            my $stub = $fields[14] // '';

            if ($primary_usable
                && $validity !~ /\A[redi]\z/
                && index($caps, 'D') < 0
                && ($stub eq '' || $stub eq '+')
                && index($caps, 's') >= 0)
            {
                $subkey_can_sign = 1;
            }
        } elsif ($type eq 'fpr') {
            if ($in_sec && !$in_subkey && !length($primary_fpr) && defined($fields[9])) {
                $primary_fpr = $fields[9];
            }
        }
    }

    return $matches_current->() ? 1 : 0;
}

# 预检指定仓库生效的 GPG 程序并输出 `--version` 文本；不可执行时以 127 退出。
sub check_gpg {
    my ($repo_path) = @_;

    unless (@_ == 1 && defined($repo_path) && length($repo_path)) {
        print STDERR "invalid check-gpg arguments\n";
        exit 1;
    }

    my $program = configured_program_in($repo_path, '^gpg\.(openpgp\.)?program$', 'gpg');
    umask $login_umask;
    exec_program($program, '--version');
}

# 从标准输入读取 `[pass_len:u32BE][passphrase][secret_key]` 载荷，纯内存双管道导入 GPG 并幂等写入 ultimate 信任度。
sub import_gpg_key {
    my ($repo_path, $fingerprint) = @_;

    unless (@_ == 2
        && defined($repo_path) && length($repo_path)
        && defined($fingerprint) && $fingerprint =~ /\A[0-9A-Fa-f]{40,}\z/)
    {
        print STDERR "invalid import-gpg-key arguments\n";
        exit 1;
    }

    $fingerprint = uc($fingerprint);

    my $limit = 4 * 1024 * 1024;
    binmode STDIN;
    my $payload = '';

    while (1) {
        my $count = sysread(STDIN, my $chunk, 65536);
        next if !defined($count) && $! == EINTR;

        unless (defined $count) {
            wipe_secret(\$payload);
            print STDERR "cannot read gpg import payload: $!\n";
            exit 1;
        }

        last if $count == 0;
        $payload .= $chunk;
        wipe_secret(\$chunk);

        if (length($payload) > $limit) {
            wipe_secret(\$payload);
            print STDERR "gpg import payload too large\n";
            exit 1;
        }
    }

    if (length($payload) < 4) {
        wipe_secret(\$payload);
        print STDERR "invalid gpg import payload\n";
        exit 1;
    }

    my $pass_len = unpack('N', $payload);

    if (4 + $pass_len >= length($payload)) {
        wipe_secret(\$payload);
        print STDERR "invalid gpg import payload\n";
        exit 1;
    }

    my $passphrase = substr($payload, 4, $pass_len);
    my $key_bytes = substr($payload, 4 + $pass_len);
    wipe_secret(\$payload);

    my $pass_buf = length($passphrase) > 0 ? ($passphrase . "\n") : '';
    wipe_secret(\$passphrase);

    my $program = configured_program_in($repo_path, '^gpg\.(openpgp\.)?program$', 'gpg');
    umask $login_umask;

    my $import_code = run_gpg_with_pipes(
        $program,
        ['--batch', '--no-tty', '--pinentry-mode', 'loopback'],
        ['--import'],
        \$key_bytes,
        length($pass_buf) > 0 ? \$pass_buf : undef,
    );

    wipe_secret(\$pass_buf);
    wipe_secret(\$key_bytes);
    exit $import_code if $import_code != 0;

    # 导入退出码为 0 后，必须确认远端钥匙环实际持有目标完整指纹的可用签名私钥，否则拒绝授予信任度。
    unless (remote_has_secret_signing_key($program, $fingerprint)) {
        print STDERR "imported secret signing key verification failed\n";
        exit 1;
    }

    # 导入并验证成功后幂等写入 ultimate 信任度（6），使服务器验签直接显示为受信任（G）。
    my $ownertrust = "$fingerprint:6:\n";
    my $trust_code = run_gpg_with_pipes(
        $program,
        ['--batch', '--no-tty', '--import-ownertrust'],
        [],
        \$ownertrust,
        undef,
    );

    if ($trust_code != 0) {
        print STDOUT "SPOOKY_GPG_STAGE=TRUST_FAILED\n";
        exit $trust_code;
    }

    exit 0;
}

# 仅在远端钥匙环确认持有目标完整指纹的可用签名私钥后，幂等写入 ultimate 信任度（6）。
sub trust_gpg_key {
    my ($repo_path, $fingerprint) = @_;

    unless (@_ == 2
        && defined($repo_path) && length($repo_path)
        && defined($fingerprint) && $fingerprint =~ /\A[0-9A-Fa-f]{40,}\z/)
    {
        print STDERR "invalid trust-gpg-key arguments\n";
        exit 1;
    }

    $fingerprint = uc($fingerprint);

    my $program = configured_program_in($repo_path, '^gpg\.(openpgp\.)?program$', 'gpg');
    umask $login_umask;

    unless (remote_has_secret_signing_key($program, $fingerprint)) {
        print STDOUT "SPOOKY_GPG_STAGE=KEY_MISSING\n";
        print STDERR "remote secret signing key missing\n";
        exit 1;
    }

    my $ownertrust = "$fingerprint:6:\n";
    my $trust_code = run_gpg_with_pipes(
        $program,
        ['--batch', '--no-tty', '--import-ownertrust'],
        [],
        \$ownertrust,
        undef,
    );

    exit $trust_code;
}

# 读取并解析交互式变基编辑器使用的 JSON 规格文件，限制体积防止异常输入。
sub read_rewrite_spec {
    my ($spec_path) = @_;
    require JSON::PP;
    require Encode;

    unless (defined($spec_path) && length($spec_path) && -f $spec_path) {
        print STDERR "rewrite spec unavailable\n";
        exit 1;
    }

    my $size = (stat $spec_path)[7];

    if (!defined($size) || $size > 64 * 1024 * 1024) {
        print STDERR "rewrite spec too large\n";
        exit 1;
    }

    open my $file, '<:raw', $spec_path or do {
        print STDERR "rewrite spec unavailable\n";
        exit 1;
    };

    local $/;
    my $raw = <$file>;
    close $file;

    my $spec = eval { JSON::PP::decode_json($raw) };

    if (!$spec || ref($spec) ne 'HASH' || ref($spec->{expected}) ne 'ARRAY' || ref($spec->{instructions}) ne 'ARRAY') {
        print STDERR "invalid rewrite spec\n";
        exit 1;
    }

    return $spec;
}

# 核对 Git 生成的交互式变基 todo 提交序列并按规格覆写指令；序列变化时向标准错误写标记并以 1 退出。
sub rewrite_sequence {
    my ($spec_path, $todo_path) = @_;

    unless (defined($spec_path) && length($spec_path) && defined($todo_path) && length($todo_path)) {
        print STDERR "rewrite-sequence arguments unavailable\n";
        exit 1;
    }

    my $spec = read_rewrite_spec($spec_path);

    open my $todo_fh, '<:raw', $todo_path or do {
        print STDERR "rewrite-sequence input unavailable\n";
        exit 1;
    };

    local $/;
    my $raw_todo = <$todo_fh>;
    close $todo_fh;

    my $todo_text = Encode::decode('UTF-8', $raw_todo // '', Encode::FB_DEFAULT());
    my $expected = $spec->{expected};
    my $instructions = $spec->{instructions};
    my $ordered = $spec->{ordered} ? 1 : 0;
    my $marker = $spec->{marker} // '';

    my @used = (0) x scalar(@$expected);
    my $count = 0;
    my $failed = 0;

    for my $line (split /\n/, $todo_text, -1) {
        $line =~ s/\r\z//;
        next if $line =~ /\A\s*(?:#|\z)/;

        # `fixup -C <sha>` 与 `fixup -c <sha>` 在第 2 字段带选项，提交哈希位于第 3 字段。
        my @fields = split ' ', $line;
        my $second = $fields[1] // '';
        my $hash = ($second =~ /\A-/) ? ($fields[2] // '') : $second;

        my $row = $count++;
        my $matched = 0;

        for my $k (0 .. $#$expected) {
            if (!$used[$k] && (!$ordered || $k == $row) && length($hash) >= 4 && index($expected->[$k], $hash) == 0) {
                $used[$k] = 1;
                $matched = 1;
                last;
            }
        }

        $failed = 1 unless $matched;
    }

    if ($failed || $count != scalar(@$expected)) {
        print STDERR Encode::encode('UTF-8', $marker) . "\n";
        exit 1;
    }

    if (@$instructions) {
        open my $out, '>:raw', $todo_path or do {
            print STDERR "rewrite-sequence output unavailable\n";
            exit 1;
        };

        print {$out} join('', map { Encode::encode('UTF-8', $_) . "\n" } @$instructions) or do {
            close $out;
            print STDERR "rewrite-sequence output unavailable\n";
            exit 1;
        };

        close $out or do {
            print STDERR "rewrite-sequence output unavailable\n";
            exit 1;
        };
    }

    exit 0;
}

# 按规格改写交互式变基的提交信息文件；规格未提供新信息时保留原文件不变。
sub rewrite_message {
    my ($spec_path, $message_path) = @_;

    unless (defined($spec_path) && length($spec_path) && defined($message_path) && length($message_path)) {
        print STDERR "rewrite-message arguments unavailable\n";
        exit 1;
    }

    my $spec = read_rewrite_spec($spec_path);

    if (defined($spec->{message})) {
        open my $out, '>:raw', $message_path or do {
            print STDERR "rewrite-message output unavailable\n";
            exit 1;
        };

        print {$out} Encode::encode('UTF-8', $spec->{message}) or do {
            close $out;
            print STDERR "rewrite-message output unavailable\n";
            exit 1;
        };

        close $out or do {
            print STDERR "rewrite-message output unavailable\n";
            exit 1;
        };
    }

    exit 0;
}

# 常驻通道只由单独启动的包装器打开，通道里的请求不能再开通道
if ($mode eq 'serve') {
    serve(@ARGV);
} else {
    dispatch($mode);
}
