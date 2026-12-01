Suggested change for `use-implicit-booleaness-not-comparison` doesn't seem right
### Bug description

```python
z = []
res = z != []
```


### Configuration

```ini
enable=use-implicit-booleaness-not-comparison
```


### Command used

```shell
pylint test.py
```


### Pylint output

```python
test.py:2:6: C1803: "z != []" can be simplified to "z", if it is strictly a sequence, as an empty list is falsey (use-implicit-booleaness-not-comparison)
```


### Expected behavior

While in an if statement `if z != []: pass` The suggestion is right, in an assignment context I don't think it is. Changing
`res = z != []` to `res = z` is not the same thing

### Pylint version

```shell
pylint 3.0.0
```


### OS / Environment

_No response_

### Additional dependencies

_No response_

