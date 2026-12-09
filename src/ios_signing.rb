# Points each app and extension target at an installed distribution profile, with manual signing.
# Automatic signing with -allowProvisioningUpdates lets Xcode mint a new Distribution certificate,
# and Apple caps those per account. Profiles come from `appsign install` (or Xcode), per target,
# since an app's widget or share extension has its own bundle id and profile.
#
# ruby ios_signing.rb <xcodeproj> <team or ""> <configuration> <app-store|ad-hoc|development|enterprise>
# Prints {"team", "certificate", "profiles": {bundle id => profile UUID}} for the export options.
require "xcodeproj"
require "digest"
require "json"
require "cfpropertylist"

project_path, team, config, kind = ARGV
KINDS = %w[app-store ad-hoc development enterprise]
abort "usage: ios_signing.rb <xcodeproj> <team> <configuration> <#{KINDS.join("|")}>" unless KINDS.include?(kind)

# `-v` still lists a revoked certificate (marked CSSMERR_TP_CERT_REVOKED); a profile for one can't sign.
installed = `security find-identity -v -p codesigning`.lines.reject { |l| l.include?("CSSMERR") }.join.upcase

dir = File.expand_path("~/Library/Developer/Xcode/UserData/Provisioning Profiles")
profiles = Dir.glob(File.join(dir, "*.mobileprovision")).filter_map do |path|
  xml = IO.popen(["security", "cms", "-D", "-i", path], err: File::NULL, &:read)
  next unless $?.success?
  CFPropertyList.native_types(CFPropertyList::List.new(data: xml).value)
rescue CFFormatError
  nil
end

# Development profiles allow debugging (get-task-allow) and list devices; ad hoc ones list devices
# without it; enterprise ones cover every device; App Store ones list none.
def kind_of(p)
  e = p["Entitlements"] || {}
  return "development" if e["get-task-allow"] == true
  return "enterprise" if p["ProvisionsAllDevices"] == true
  p.key?("ProvisionedDevices") ? "ad-hoc" : "app-store"
end

# 2 for the bundle's own profile, 1 for a wildcard one covering it (TEAM.* or TEAM.com.foo.*),
# which Xcode makes for development but can't carry capabilities like app groups.
def id_match(profile_id, app_id)
  return 2 if profile_id == app_id
  profile_id.to_s.end_with?("*") && app_id.start_with?(profile_id.chomp("*")) ? 1 : 0
end

def pick(profiles, app_id, kind, installed)
  candidates = profiles.select do |p|
    (p["Platform"] || []).include?("iOS") &&
      kind_of(p) == kind &&
      id_match((p["Entitlements"] || {})["application-identifier"], app_id) > 0 &&
      !(p["DeveloperCertificates"] || []).empty?
  end
  candidates.map { |p|
    sha1 = Digest::SHA1.hexdigest(p["DeveloperCertificates"][0]).upcase
    match = id_match(p["Entitlements"]["application-identifier"], app_id)
    [installed.include?(sha1) ? 1 : 0, match, p["ExpirationDate"], p["UUID"], sha1, p["Name"], p["IsXcodeManaged"] == true]
  }.max
end

if team.to_s.empty?
  teams = installed.scan(/DISTRIBUTION: .*\(([A-Z0-9]{6,})\)"/).flatten.uniq
  # An Apple Development certificate's parenthesised id is the person's, not the team's, so a
  # development build without a distribution certificate takes the team from its profiles.
  if teams.empty? && kind == "development"
    teams = profiles.select { |p| kind_of(p) == "development" }.flat_map { |p| p["TeamIdentifier"] || [] }.uniq
  end
  abort "no #{kind == "development" ? "development profile or " : ""}distribution certificate in the login keychain (`appsign install` adds one)" if teams.empty?
  abort "the keychain has certificates for several teams (#{teams.join(", ")}); set appleTeamId in eas.json's submit profile or LAUNCHBAY_APPLE_TEAM_ID" if teams.size > 1
  team = teams.first
end

project = Xcodeproj::Project.open(project_path)
signed = {}
certs = []
managed = []
project.native_targets.each do |target|
  next unless target.product_type.to_s =~ /application|app-extension|extensionkit-extension/
  settings = target.build_configuration_list[config]&.build_settings
  abort "target #{target.name} has no #{config} configuration" unless settings
  bundle = settings["PRODUCT_BUNDLE_IDENTIFIER"].to_s
  abort "target #{target.name}: can't resolve bundle id #{bundle.inspect}" if bundle.empty? || bundle.include?("$")
  found = pick(profiles, "#{team}.#{bundle}", kind, installed)
  hint = kind == "development" ? "Xcode makes one when it runs the app on a registered device" : "`appsign install` fetches it"
  abort "no installed #{kind} profile for #{bundle} (team #{team}); #{hint}" unless found
  has_cert, _, _, uuid, sha1, name, xcode_managed = found
  abort "the #{kind} profile for #{bundle} (#{name}) is for a certificate this Mac doesn't have, or one that's been revoked or expired; make a new profile for this Mac's certificate" if has_cert.zero?
  warn "#{target.name}: #{bundle} -> #{name} (#{uuid})"
  settings["DEVELOPMENT_TEAM"] = team
  # Expo's template sets an sdk-conditional identity that would win over the plain one.
  settings.delete("CODE_SIGN_IDENTITY[sdk=iphoneos*]")
  if xcode_managed
    # Xcode refuses its own team profiles under manual signing. Automatic signing without
    # -allowProvisioningUpdates only uses what's installed, so it still can't mint certificates.
    settings["CODE_SIGN_STYLE"] = "Automatic"
    settings.delete("PROVISIONING_PROFILE_SPECIFIER")
    settings["CODE_SIGN_IDENTITY"] = kind == "development" ? "Apple Development" : "Apple Distribution"
  else
    settings["CODE_SIGN_STYLE"] = "Manual"
    settings["PROVISIONING_PROFILE_SPECIFIER"] = uuid
    settings["CODE_SIGN_IDENTITY"] = sha1
  end
  managed << xcode_managed
  signed[bundle] = uuid
  certs << sha1
end
abort "no app target in #{project_path}" if signed.empty?
# shortcut: the export takes one signing certificate; profiles of one app on different
# certificates would need per-target re-signing, which none of ours do.
abort "this app's profiles use different certificates; re-issue them on one" if certs.uniq.size > 1
# The export is signed one way for every target.
abort "this app mixes Xcode-managed and manually made #{kind} profiles; use one or the other for every target" if managed.uniq.size > 1
project.save
puts JSON.generate(team: team, style: managed.first ? "automatic" : "manual", certificate: certs.first, profiles: signed)
