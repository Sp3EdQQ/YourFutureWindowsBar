# WindowsBar

<a href="README.md"><img src="zrzuty/jezyk/pl-wybrany.svg" alt="Polski (wybrany)" height="34"></a> <a href="README.en.md"><img src="zrzuty/jezyk/en.svg" alt="English" height="34"></a>

## Spis treści

- [Co robi ten program](#co-robi-ten-program)
- [Jak zainstalować](#jak-zainstalować)
- [Jak używać](#jak-używać)
- [Pomoc](#pomoc)
- [Technologia](#technologia)

## Co robi ten program

Pasek zadań w Windows 11 pokazuje tylko ikony i zegar? Ten program zastępuje go własnym paskiem, na którym masz też pogodę, muzykę, kalendarz i wszystko, co chcesz mieć pod ręką.

Na przykład obok otwartych aplikacji widzisz, co teraz gra, ile zajmuje pamięć i ile baterii zostało w słuchawkach. Najeżdżasz na aplikację i widzisz podgląd jej okien. Przeciągasz jedną na drugą i masz grupę.

Zwykły pasek zadań pozwala zmienić niewiele. Ten postawisz przy dowolnej krawędzi ekranu, ukryjesz, powiększysz i przebierzesz w jeden z gotowych motywów. Gdy go zamkniesz, pasek Windows wraca na miejsce.

## Jak zainstalować

1. Pobierz **windows-bar-rs.exe** z [najnowszego wydania](https://github.com/Sp3EdQQ/YourFutureWindowsBar/releases/latest).
2. Przenieś plik do osobnego folderu, na przykład `C:\WindowsBar`.
3. Uruchom go. Jeśli Windows pokaże ostrzeżenie, kliknij **Więcej informacji**, a potem **Uruchom mimo to**. Pojawia się, bo program nie ma płatnego podpisu.

Potrzebny jest 64-bitowy Windows 11. Niczego więcej nie trzeba instalować.

## Jak używać

1. Kliknij puste miejsce na pasku prawym przyciskiem i wybierz **Widżety…**. Przy tych, które chcesz mieć, kliknij **Dodaj**.
2. Przeciągnij je na pasku w wybrane miejsce. Dopóki okno jest otwarte, czerwony „−” usuwa widżet.
3. Z tego samego menu wybierz **Ustawienia paska…**. Zmienisz tam położenie, rozmiar, ukrywanie i motyw.
4. Włącz **Uruchamiaj z systemem Windows**, żeby pasek pojawiał się razem z komputerem.

Do wyboru jest około 100 widżetów: zegary, pogoda, muzyka, głośność, stan komputera, zadania, notatki, kursy walut i akcji, kalendarze, GitHub, Garmin czy limity asystentów AI. Część z nich, na przykład GitHub, poprosi o dane do Twojego konta.

## Pomoc

- **Pasek Windows nie wrócił:** naciśnij Win+R i wpisz ścieżkę do programu z dopiskiem `--restore`, na przykład `"C:\WindowsBar\windows-bar-rs.exe" --restore`.
- **Chcesz wrócić do zwykłego paska:** kliknij puste miejsce prawym przyciskiem i wybierz **Zamknij WindowsBar**.
- **Coś nie działa:** [opisz problem](https://github.com/Sp3EdQQ/YourFutureWindowsBar/issues) i dołącz plik `windows-bar-rs.log` z folderu `%APPDATA%\windows-bar-rs`.
- **Aktualizacja:** zamknij pasek i podmień plik exe na nowszy. Program nie aktualizuje się sam, a ustawienia zostają.
- **Usuwanie:** wyłącz **Uruchamiaj z systemem Windows**, zamknij pasek i usuń plik exe. Ustawienia są w `%APPDATA%\windows-bar-rs`, a zapisane klucze w `%LOCALAPPDATA%\windows-bar-rs`.

## Technologia

Program jest napisany w Ruście. Rysuje go Direct2D i DirectWrite na DirectComposition, a układ liczy biblioteka Taffy. Czcionki i motywy są w jednym pliku exe. Z internetem łączą się widżety, które tego potrzebują, na przykład pogoda (Open-Meteo) i kursy. Klucze do Twoich kont szyfruje DPAPI, czyli ochrona wbudowana w Windows, i nie trafiają one do pliku z ustawieniami.

### Jeden program bez środowiska w tle

Ten pasek to natywna wersja projektu windows-bar, napisanego w TypeScripcie. Taki program potrzebuje do działania środowiska JavaScript, które musi pracować cały czas razem z paskiem.

Tutaj każda funkcja została przepisana na Rusta, razem z silnikiem okien, układu i animacji. Zachowanie jest takie samo, a dodatkowe środowisko znika. [PORTING.md](PORTING.md) pokazuje plik po pliku, co skąd pochodzi, i wyjaśnia decyzje techniczne.

### Pasek Windows zawsze wraca

Program, który ukrywa pasek zadań, może się zawiesić i zostawić Cię bez niego.

- **Pilnuje go drugi proces.** Gdy pasek przestanie działać, ten proces przywraca pasek Windows i zajęte miejsce na ekranie.
- **Jest wyjście awaryjne.** Opcja `--restore` działa także wtedy, gdy program nie jest uruchomiony.

### Opcje wiersza poleceń

Naraz działa jeden pasek. Ponowne uruchomienie programu otwiera jego ustawienia.

| Opcja | Co robi |
|---|---|
| `--settings` | otwiera ustawienia |
| `--widgets` | otwiera listę widżetów |
| `--quit` | zamyka pasek |
| `--restore` | przywraca pasek Windows |
| `--autostart on\|off` | włącza lub wyłącza uruchamianie z Windows |
| `--probe` | wypisuje, co program odczytał z tego komputera |
| `--dock-bench [klatki]` | mierzy, ile czasu zajmuje rysowanie paska |

Własne motywy wrzuć do `%APPDATA%\windows-bar-rs\themes\<nazwa>`. Format jest taki jak w [opentaskbar](https://github.com/alztrk/opentaskbar).

### Budowanie ze źródeł

Potrzebny jest [Rust](https://rustup.rs) z zestawem GNU. Visual Studio nie jest potrzebne.

```powershell
rustup toolchain install stable-x86_64-pc-windows-gnu
cargo build --release
```

Gotowy plik pojawi się w `target\release\windows-bar-rs.exe`. Jego uruchomienie od razu ukrywa pasek Windows.

`cargo run` uruchamia wersję testową, która wypisuje dziennik w konsoli. Umie ona narysować pasek do pliku PNG bez ruszania tego, który już działa:

```powershell
cargo run -- --dock-capture dock.png
```

Podobnie działają `--gallery-capture` (ustawienia) i `--flyout-capture` (wysuwane panele), a `--engine-test`, `--hotkey-check` i `--backup-check` sprawdzają obsługę myszy, skróty i kopię zapasową. Czytają one Twoje prawdziwe ustawienia, więc do prób wskaż w `APPDATA` folder z ich kopią.

Kod formatuje `rustfmt`. GitHub Actions buduje exe przy każdej zmianie na `master`, a tag zgodny z wersją w `Cargo.toml`, na przykład `v0.1.0`, publikuje wydanie z plikiem i sumą kontrolną.

| Folder | Zawartość |
|---|---|
| `src/ui`, `src/rt.rs` | silnik okien, układu, rysowania i animacji oraz pętla zdarzeń |
| `src/native` | funkcje Windows: ikony przy zegarze, podglądy okien, dźwięk, Wi-Fi |
| `src/services` | dane dla widżetów |
| `src/dock`, `src/menu`, `src/gallery` | pasek, menu i okno ustawień |
| `src/widgets` | widżety |
| `assets` | czcionki, ikona i motywy |

### Cudze elementy

- Czcionka [Inter](https://github.com/rsms/inter), [SIL Open Font License 1.1](assets/fonts/LICENSE.txt).
- Motywy, domyślne kolory i część funkcji są wzorowane na [opentaskbar](https://github.com/alztrk/opentaskbar), [licencja MIT](assets/themes/LICENSE-opentaskbar.txt).
- Ikony [Lucide](https://lucide.dev), licencja ISC.
