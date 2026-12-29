A surface is a screen that a program offers: it sends pictures and takes input. Any program can be one, for whatever it can draw and operate: a remote desktop, a device, a game, a window.

Hand it to Skydive in one of two ways:

  jush skydive run --via "python3 screen.py" "<task>"
      Starts the program and speaks with it over its stdin and stdout. It writes frames alone to stdout; what it writes to stderr shows when it fails. It runs without a shell, in your directory and with your environment. It stays between a stop and the next send, until nobody used it for 30 minutes.
  jush skydive run --surface <address> "<task>"
      Connects to a program that runs already and listens at the absolute path of a Unix socket, or at a named pipe \\.\pipe\jush-<name> on Windows. Each task, and each send to a stopped one, is a new connection.

Skydive knows of the screen what it sees. The service takes every screen for a Mac's, or a Windows computer's (--session), and what its instructions say of keys and apps may not hold on yours: say in --context what the screen is and what clicks, scrolling and keys do on it.

Both ways carry frames: a 4-byte big-endian length of what follows it, 1 byte for the kind, and the payload, at most 16 MiB together.

  kind 1  a message, one JSON object, both ways
  kind 5  a picture, a whole JPEG, from you
  kind 4  a picture, an H.264 access unit in Annex B, from you; the first after each screen is a key frame with its SPS and PPS in front

You receive:

  {"type":"hello","platform":"mac"|"windows"}
      First on each connection: whose keyboard Skydive has. Answer with screen within 10 seconds and a picture within 10 more, also when you did before.
  {"type":"input","input":{...}}
      One of these. x and y are in the size you gave; modifiers adds 1 Alt, 2 Control, 4 Meta, 8 Shift.
      {"type":"pointer","action":"move"|"down"|"up","x":0,"y":0,"button":"none"|"left"|"middle"|"right","buttons":0,"clickCount":1,"modifiers":0}
          buttons adds what is held: 1 left, 2 right, 4 middle. A second click has clickCount 2.
      {"type":"wheel","x":0,"y":0,"deltaX":0,"deltaY":120,"modifiers":0}
          In your pixels; a positive deltaY scrolls down.
      {"type":"key","action":"down"|"up","key":"Enter","code":"Enter","keyCode":13,"modifiers":0,"repeat":false,"location":0,"text":"a","altGraph":false}
          key and code as a web page's keyboard events name them. text is what the key types, absent for one that types nothing. Shortcuts are those of hello's platform: on a Mac Meta+C copies.
      {"type":"text","text":"Alex"}
          Text to type as it is.
  {"type":"release"}
      Let go every key and button.
  {"type":"mark","mark":7}
      Answer with taken, or refused, and then with reached, always: Skydive waits for both.

You send:

  {"type":"screen","name":"Office desktop","width":1280,"height":720}
      Your answer to hello, and again before the first picture of another size. The name is what the user reads, at most 200 characters. Each side is at most 4096.
  a picture
      Whenever the screen changed, also by itself.
  {"type":"taken","mark":7}
      The screen took all input before the mark.
  {"type":"refused","mark":7,"reason":"Only Alex may press Pay"}
      In place of taken: you did not do the input since the mark before. Skydive reads the reason, word for word, and goes on; what it planned behind that input is dropped, and release follows. A release can't be refused.
  {"type":"reached","mark":7}
      The pictures you sent show what that input did: send the picture first, if anything changed.
  {"type":"gone","reason":"The desktop signed out"}
      The screen can't be used any more. Then end.

A whole one, which needs Pillow:

