# Two simultaneous sessions on one synthetic account. Leaves test data behind.
require "bigdecimal"
require "csv"
require "date"
require "net/http"
require "securerandom"

ORIGIN = ENV.fetch("WORTH_QA_ORIGIN", "")
abort "Use a disposable server on http://localhost:PORT and pass --disposable" unless
  ORIGIN.match?(%r{\Ahttp://localhost:[1-9]\d{0,4}\z}) && ARGV == ["--disposable"]
PORT = URI(ORIGIN).port
abort "Invalid port" unless (1024..65535).cover?(PORT)

class WorthSession
  attr_reader :times

  def initialize
    @http = Net::HTTP.new("localhost", PORT, nil)
    @http.ipaddr = "127.0.0.1"
    @http.open_timeout = 3
    @http.read_timeout = 10
    @http.max_retries = 0
    @http.start
    @times = []
  end

  def request(path, fields = nil)
    req = fields ? Net::HTTP::Post.new(path) : Net::HTTP::Get.new(path)
    req["Cookie"] = @cookie if @cookie
    if fields
      req["Origin"] = ORIGIN
      form = fields.merge(authenticity_token: @token || raise("Missing CSRF token"))
      if fields[:file]
        req.set_form(form.map { |k, v| [k.to_s, v] }, "multipart/form-data")
      else
        req.set_form_data(form)
      end
    end
    started = Process.clock_gettime(Process::CLOCK_MONOTONIC)
    response = @http.request(req)
    @times << 1000 * (Process.clock_gettime(Process::CLOCK_MONOTONIC) - started)
    raise "#{req.method} #{path} returned #{response.code}" unless response.code == (fields ? "303" : "200")
    @cookie = response["set-cookie"].split(";").first if response["set-cookie"]
    @token = response.body[/name="csrf-token" content="([^"]+)"/, 1] unless fields || path.end_with?(".csv")
    response.body
  end

  def close
    @http.finish if @http.started?
  end
end

sessions = []
begin
  login = {email: "load-#{SecureRandom.uuid}@example.test", password: SecureRandom.hex(24)}
  %w[/sign_up /sign_in].each_with_index do |path, index|
    session = WorthSession.new
    sessions << session
    session.request(path)
    session.request(path, index.zero? ? login.merge(password_confirmation: login[:password]) : login)
    session.request("/")
    session.times.clear
  end
  ledger = 40.times.to_h do |i|
    ["QA purchase #{i}", i.even? ? "10.1234" : "-2.0001"]
  end
  day = Date.today.iso8601
  workers = sessions.each_with_index.map do |session, index|
    Thread.new do
      ledger.to_a.each_slice(2) do |pair|
        name, amount = pair[index]
        session.request("/transactions", name: name, amount: amount, date: day, iso_currency_code: "USD")
        session.request("/transactions")
        session.request("/")
      end
    end
  end
  workers.each(&:value)
  sessions.each do |session|
    rows = CSV.parse(session.request("/transactions.csv"), headers: true)
    actual = rows.to_h { |row| [row["Description"], BigDecimal(row["Amount"])] }
    expected = ledger.transform_values { |amount| BigDecimal(amount) }
    raise "Missing, extra or incorrect exported transaction" unless rows.size == ledger.size && actual == expected
    raise "Unexpected currency" unless rows.all? { |row| row["Currency"] == "USD" }
  end
  # Leave an encrypted preview to exercise recovery with a real key check.
  File.open(File.join(__dir__, "fixtures", "mint.csv"), "rb") do |file|
    sessions.first.request("/imports", file: file)
  end
  raise "Missing shared preview" unless sessions.last.request("/imports/new").include?("mint.csv")
  times = sessions.flat_map(&:times).sort
  puts "Both exports match all #{ledger.size} amounts. Total USD #{ledger.values.sum { |v| BigDecimal(v) }.to_s("F")}"
  puts format("%d measured requests, median %.1f ms, p95 %.1f ms, max %.1f ms",
              times.size, times[times.size / 2], times[(times.size * 0.95).ceil - 1], times.last)
ensure
  sessions.each(&:close)
end
