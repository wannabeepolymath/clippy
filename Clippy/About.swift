import Cocoa

class About {
  @objc
  func openAbout(_ sender: NSMenuItem?) {
    let credits = NSMutableAttributedString(
      string: "Website",
      attributes: [.link: "https://clippy-olive.vercel.app"]
    )
    credits.append(NSAttributedString(string: "  ·  ", attributes: [.foregroundColor: NSColor.secondaryLabelColor]))
    credits.append(NSAttributedString(
      string: "GitHub",
      attributes: [.link: "https://github.com/wannabeepolymath"]
    ))
    credits.setAlignment(.center, range: NSRange(location: 0, length: credits.length))

    var options: [NSApplication.AboutPanelOptionKey: Any] = [.credits: credits]
    options[.applicationIcon] = Bundle.main.image(forResource: "AppIcon")

    NSApp.activate(ignoringOtherApps: true)
    NSApp.orderFrontStandardAboutPanel(options: options)
  }
}
