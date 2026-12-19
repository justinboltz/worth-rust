# Runs without a database or a backup key. Only a loopback listener is used.
require "open3"
require "socket"
require "io/wait"
require "tmpdir"

def check(mode, expected, env)
  out, status = Open3.capture2e({"PATH" => ENV.fetch("PATH"), "TZ" => "Pacific/Honolulu"}.merge(env),
                              RbConfig.ruby, File.expand_path("../bin/ops", __dir__), mode, unsetenv_others: true)
  raise "Unexpected result for #{mode}: #{out}" unless status.success? == expected
  raise "Sensitive values printed" if out.include?("private-marker")
end

def probe(status, body, ok)
  TCPServer.open("127.0.0.1", 0) do |server|
    thread = Thread.new do
      ["/up", "/ready"].each do |path|
        break unless server.wait_readable(5)
        socket = server.accept
        begin
          raise "Wrong probe path" unless socket.gets.start_with?("GET #{path} ")
          socket.each_line { |line| break if line == "\r\n" }
          code, content = path == "/up" ? [200, "OK"] : [status, body]
          socket.write("HTTP/1.1 #{code} Result\r\nContent-Length: #{content.bytesize}\r\n" \
                       "Cache-Control: no-store\r\nConnection: close\r\n\r\n#{content}")
        ensure
          socket.close
        end
      end
    end
    check("health", ok, "WORTH_ORIGIN" => "http://localhost:#{server.addr[1]}")
    thread.value
  end
end

Dir.mktmpdir do |dir|
  env = {"WORTH_BACKUP_DIR" => dir}
  check("freshness", false, env)
  now = Time.now.utc
  archive = ->(time) { File.join(dir, time.strftime("worth-%Y%m%dT%H%M%SZ.dump.gpg")) }
  File.write(archive.call(now - 27 * 3600), "old snapshot", perm: 0o600)
  check("freshness", false, env)
  file = archive.call(now)
  File.write(file, "", perm: 0o600)
  check("freshness", false, env)
  File.write(file, "fixture")
  check("freshness", true, env)
  File.chmod(0o644, file)
  check("freshness", false, env)
  File.chmod(0o600, file)
  File.utime(now, now - 27 * 3600, file)
  check("freshness", false, env)
  File.utime(now, now, file)
  File.symlink(file, archive.call(now + 10))
  check("freshness", false, env)
  File.write(archive.call(now + 3600), "future", perm: 0o600)
  check("freshness", false, env)
  File.open(dir) do |lock|
    lock.flock(File::LOCK_EX)
    check("backup", false, env.merge("WORTH_BACKUP_PUBLIC_KEY" => "/private-marker"))
  end
end
check("health", false, "WORTH_ORIGIN" => "http://example.test")
check("health", false, "WORTH_ORIGIN" => "https://example.test/?key=private-marker")
probe(200, "", true)
probe(503, "", false)
probe(302, "", false)
probe(200, "private-marker", false)
puts "Backup freshness, permissions and service checks passed"
